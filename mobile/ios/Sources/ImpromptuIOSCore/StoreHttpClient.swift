import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

// MARK: - Protocol Constants

/// Canonical wire constants matching `plugins/store_http` (`specs/service-topology.md`).
public enum StoreHttpProtocol {
    public static let serviceName = ImpromptuConstants.serviceName
    public static let protocolVersion: UInt32 = 2
    public static let apiPrefix = "/api/v1"
    public static let protocolVersionHeader = "x-imp-protocol-version"
    public static let principalHeader = "x-impromptu-principal"
    public static let lastEventIdHeader = "Last-Event-ID"
    public static let ifNoneMatchHeader = "If-None-Match"
    public static let defaultMaxCacheEntries = 128
    public static let defaultRetryMs: UInt64 = 250
    public static let defaultMaxRetryMs: UInt64 = 15_000
    /// Minimum post-`hello` stream lifetime before EOF resets SSE reconnect backoff
    /// when no `store_event` or `heartbeat` frame has arrived.
    public static let defaultMinHealthyStreamMs: UInt64 = 5_000
    public static let defaultCommitMaxRetries = 2
    public static let defaultRequestTimeoutSeconds: TimeInterval = 30
    public static let defaultSSEIdleTimeoutSeconds: TimeInterval = 45
    /// Matches `plugins/store_http` `MAX_STORE_FILE_ACTION_BYTES + 64 KiB`.
    public static let defaultMaxSSEFrameBytes = 16 * 1024 * 1024 + 64 * 1024
    public static let maxSSEErrorBodyBytes = 64 * 1024
    /// Dedicated device-only Keychain service for `StoreConnectionPool` Bearer tokens,
    /// intentionally isolated from `ImpromptuConstants.keychainService`.
    public static let keychainService = "is.suo.impromptu.store.v1"

    /// Canonical relative store API prefix for a same-origin `StaticUiHost` proxied store
    /// (`/stores/<storeId>/api/v1`), or `nil` when `storeId` is invalid.
    public static func storeApiPrefix(forProxiedStoreId storeId: String, innerPrefix: String = apiPrefix) -> String? {
        guard StoreConnectionPool.isValidStoreId(storeId),
              let norm = try? NormalizedServerURL.normalizeBasePath(innerPrefix),
              norm == apiPrefix || norm.hasPrefix("/api/") else {
            return nil
        }
        return "/stores/\(storeId)\(norm)"
    }

    /// Validates a same-origin `StaticUiHost` proxied store mount (`/stores/<storeId>`),
    /// returning `""` for `nil`/empty and `nil` for any malformed or non-proxied path.
    public static func normalizeProxiedStoreMountPrefix(_ raw: String?) -> String? {
        guard let raw else { return "" }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return "" }
        guard trimmed.hasPrefix("/stores/") else { return nil }
        let storeId = String(trimmed.dropFirst("/stores/".count))
        guard StoreConnectionPool.isValidStoreId(storeId) else { return nil }
        return "/stores/\(storeId)"
    }

    /// Extracts the same-origin `StaticUiHost` proxied store mount (`/stores/<storeId>`) from
    /// a `store_api_prefix` of the form `/stores/<storeId>/api/v1`, or `""` for direct/legacy prefixes.
    public static func proxiedStoreMountPrefix(fromStoreApiPrefix raw: String?) -> String {
        guard let raw else { return "" }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/stores/") else { return "" }
        let rest = trimmed.dropFirst("/stores/".count)
        guard let slash = rest.firstIndex(of: "/") else { return "" }
        let storeId = String(rest[..<slash])
        guard StoreConnectionPool.isValidStoreId(storeId) else { return "" }
        let tail = String(rest[slash...])
        guard let normalizedTail = try? NormalizedServerURL.normalizeBasePath(tail),
              normalizedTail == apiPrefix || normalizedTail.hasPrefix("/api/") else {
            return ""
        }
        return "/stores/\(storeId)"
    }

    /// True when an outbox entry's `storeId` belongs to the paired Direct-Store endpoint
    /// (`"default"`, or the exact `<id>` of a `/stores/<id>/api/...` proxied mount). Sibling
    /// `/stores/<other>` upstreams must never receive the paired store's `PairingCredentials`.
    public static func acceptsOutboxStoreId(_ storeId: String, forDirectStoreApiPrefix raw: String) -> Bool {
        if storeId == "default" { return true }
        guard StoreConnectionPool.isValidStoreId(storeId) else { return false }
        return proxiedStoreMountPrefix(fromStoreApiPrefix: raw) == "/stores/\(storeId)"
    }
}

// MARK: - JSONValue Codable Support

extension JSONValue: Codable {
    public init(from decoder: any Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let flag = try? container.decode(Bool.self) {
            self = .bool(flag)
        } else if let intValue = try? container.decode(Int64.self) {
            self = .int(intValue)
        } else if let doubleValue = try? container.decode(Double.self) {
            guard doubleValue.isFinite else {
                throw DecodingError.dataCorruptedError(
                    in: container,
                    debugDescription: "JSON number must be finite."
                )
            }
            self = .double(doubleValue)
        } else if let stringValue = try? container.decode(String.self) {
            self = .string(stringValue)
        } else if let arrayValue = try? container.decode([JSONValue].self) {
            self = .array(arrayValue)
        } else if let objectValue = try? container.decode([String: JSONValue].self) {
            self = .object(objectValue)
        } else {
            throw DecodingError.dataCorruptedError(
                in: container,
                debugDescription: "Unsupported JSON value."
            )
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null:
            try container.encodeNil()
        case let .bool(flag):
            try container.encode(flag)
        case let .int(intValue):
            try container.encode(intValue)
        case let .double(doubleValue):
            guard doubleValue.isFinite else {
                throw EncodingError.invalidValue(
                    doubleValue,
                    EncodingError.Context(
                        codingPath: encoder.codingPath,
                        debugDescription: "JSON number must be finite."
                    )
                )
            }
            try container.encode(doubleValue)
        case let .string(stringValue):
            try container.encode(stringValue)
        case let .array(arrayValue):
            try container.encode(arrayValue)
        case let .object(objectValue):
            try container.encode(objectValue)
        }
    }
}

// MARK: - Error & Auth Types

/// All 14 machine-readable `E_*` error codes emitted by `plugins/store_http`.
public enum StoreErrorCode: String, Codable, CaseIterable, Equatable, Sendable {
    case unauthorized = "E_UNAUTHORIZED"
    case permissionDenied = "E_PERMISSION_DENIED"
    case vetoed = "E_VETOED"
    case preconditionFailed = "E_PRECONDITION_FAILED"
    case idempotencyMismatch = "E_IDEMPOTENCY_MISMATCH"
    case opUnknown = "E_OP_UNKNOWN"
    case validation = "E_VALIDATION"
    case notFound = "E_NOT_FOUND"
    case payloadTooLarge = "E_PAYLOAD_TOO_LARGE"
    case upgradeRequired = "E_UPGRADE_REQUIRED"
    case depthExceeded = "E_DEPTH_EXCEEDED"
    case notImplemented = "E_NOT_IMPLEMENTED"
    case unavailable = "E_UNAVAILABLE"
    case internalError = "E_INTERNAL"

    static func fallback(forStatus status: Int) -> StoreErrorCode {
        switch status {
        case 400: return .validation
        case 401: return .unauthorized
        case 403: return .permissionDenied
        case 404: return .notFound
        case 409: return .preconditionFailed
        case 413: return .payloadTooLarge
        case 426: return .upgradeRequired
        case 501: return .notImplemented
        case 503: return .unavailable
        case 508: return .depthExceeded
        case 300..<400 where status != 304: return .permissionDenied
        default: return .internalError
        }
    }
}

/// Deterministic reason emitted on an SSE `event: resync` frame.
public enum ResyncReason: String, Codable, CaseIterable, Equatable, Sendable {
    case storeChanged = "store_changed"
    case schemaChanged = "schema_changed"
    case cursorAhead = "cursor_ahead"
    case gapExceeded = "gap_exceeded"
    case aclChanged = "acl_changed"

    /// True for `*_changed` reasons that invalidate viewer-scoped weak-ETag entries.
    public var invalidatesETagCache: Bool {
        switch self {
        case .storeChanged, .schemaChanged, .aclChanged:
            return true
        case .cursorAhead, .gapExceeded:
            return false
        }
    }
}

/// Typed HTTP or protocol error returned by `StoreHttpClient`.
public struct StoreHttpError: Error, Equatable, Sendable, CustomStringConvertible {
    public let status: Int
    public let code: StoreErrorCode
    /// Exact wire `code` string when present, preserving unknown future `E_*` codes.
    public let rawCode: String
    public let message: String
    /// Optional vetoing hook function from the wire `"func"` field.
    public let funcName: String?
    /// Server protocol version from `x-imp-protocol-version` or `/api/hello`.
    public let serverVersion: UInt32?
    /// Server minimum supported protocol version from `/api/hello` on `426`.
    public let minVersion: UInt32?
    /// True when the response was a refused `3xx` redirect (excluding `304`).
    public let isRedirect: Bool

    public init(
        status: Int,
        code: StoreErrorCode? = nil,
        rawCode: String? = nil,
        message: String? = nil,
        funcName: String? = nil,
        serverVersion: UInt32? = nil,
        minVersion: UInt32? = nil,
        isRedirect: Bool = false
    ) {
        let trimmedRaw = rawCode?.isEmpty == false ? rawCode : nil
        let resolvedCode = code
            ?? trimmedRaw.flatMap(StoreErrorCode.init(rawValue:))
            ?? StoreErrorCode.fallback(forStatus: status)
        self.status = status
        self.code = resolvedCode
        self.rawCode = trimmedRaw ?? resolvedCode.rawValue
        if let message, !message.isEmpty {
            self.message = message
        } else {
            self.message = "HTTP \(status)"
        }
        self.funcName = funcName?.isEmpty == false ? funcName : nil
        self.serverVersion = serverVersion
        self.minVersion = minVersion
        self.isRedirect = isRedirect
    }

    public var isUpgradeRequired: Bool {
        status == 426 || code == .upgradeRequired
    }

    public var description: String {
        "StoreHttpError(status: \(status), code: \(rawCode), message: \(message))"
    }
}

/// Client-side boundary validation, decoding, and framing errors.
public enum StoreClientError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidStoreId(String)
    case invalidToken
    case invalidPrincipal(String)
    case invalidProtocolVersion(UInt32)
    case invalidTimeout(String)
    case invalidMaxSSEFrameBytes(Int)
    case invalidBlobDigest(String)
    case invalidHeaderValue(String)
    case invalidURL(String)
    case encodingFailed(String)
    case decodingFailed(String)
    case invalidSSEUTF8
    case sseFrameTooLarge(limit: Int)
    case missingStoredToken(String)
    case unknownStore(String)
    case keychainStatus(Int32)

    public var description: String {
        switch self {
        case let .invalidStoreId(id):
            return "Invalid storeId '\(id)' (expected ^[a-z0-9][a-z0-9_-]{0,31}$)."
        case .invalidToken:
            return "Bearer token must be non-empty visible ASCII without whitespace or control characters."
        case let .invalidPrincipal(value):
            return "Invalid principal '\(value)' (expected 'human:<id>' or 'agent:<id>')."
        case let .invalidProtocolVersion(version):
            return "Invalid protocol version \(version) (must be >= 1)."
        case let .invalidTimeout(name):
            return "Timeout '\(name)' must be finite and greater than 0."
        case let .invalidMaxSSEFrameBytes(limit):
            return "maxSSEFrameBytes (\(limit)) must be greater than 0."
        case let .invalidBlobDigest(digest):
            return "Invalid blob digest '\(digest)' (expected 64-character lowercase hex SHA-256)."
        case let .invalidHeaderValue(name):
            return "Header '\(name)' contains invalid control or non-ASCII characters."
        case let .invalidURL(detail):
            return "Invalid Store URL: \(detail)"
        case let .encodingFailed(detail):
            return "Failed to encode Store request: \(detail)"
        case let .decodingFailed(detail):
            return "Failed to decode Store response: \(detail)"
        case .invalidSSEUTF8:
            return "SSE stream contained invalid UTF-8 bytes."
        case let .sseFrameTooLarge(limit):
            return "SSE frame exceeded maximum size of \(limit) bytes."
        case let .missingStoredToken(storeId):
            return "No stored Bearer token found for store '\(storeId)'."
        case let .unknownStore(storeId):
            return "Store '\(storeId)' is not registered."
        case let .keychainStatus(status):
            return "Store Keychain operation failed (OSStatus \(status))."
        }
    }
}

/// Per-store authentication configuration (Bearer token is always redacted in descriptions).
public enum StoreAuth: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    case none
    case bearer(String)

    public var description: String {
        switch self {
        case .none: return "StoreAuth.none"
        case .bearer: return "StoreAuth.bearer(<redacted>)"
        }
    }

    public var debugDescription: String { description }
}

// MARK: - Wire Models

/// Limits block in `HelloResponse`.
public struct HelloLimits: Codable, Equatable, Sendable {
    public let maxBlobBytes: UInt64
    public let sseMaxGap: UInt64

    enum CodingKeys: String, CodingKey {
        case maxBlobBytes = "max_blob_bytes"
        case sseMaxGap = "sse_max_gap"
    }

    public init(maxBlobBytes: UInt64, sseMaxGap: UInt64) {
        self.maxBlobBytes = maxBlobBytes
        self.sseMaxGap = sseMaxGap
    }
}

/// Push metadata block in `HelloResponse`.
public struct HelloPush: Codable, Equatable, Sendable {
    public let enabled: Bool
    public let modes: [String]
    public let webpushVapidPubkey: String?

    enum CodingKeys: String, CodingKey {
        case enabled
        case modes
        case webpushVapidPubkey = "webpush_vapid_pubkey"
    }

    public init(enabled: Bool, modes: [String], webpushVapidPubkey: String?) {
        self.enabled = enabled
        self.modes = modes
        self.webpushVapidPubkey = webpushVapidPubkey
    }
}

/// Unauthenticated protocol v2 discovery handshake returned by `GET /api/hello`.
public struct HelloResponse: Codable, Equatable, Sendable {
    public let service: String
    public let role: String
    public let instanceId: String
    public let displayName: String?
    public let protocolVersion: UInt32
    public let minProtocolVersion: UInt32
    public let serverVersion: String
    public let storeApiPrefix: String
    public let uiVersion: String
    public let assetManifestHash: String
    public let schemaVersion: UInt64
    public let minClientSchema: UInt64
    public let basePath: String
    public let authModes: [String]
    public let capabilities: [String]
    public let limits: HelloLimits
    public let push: HelloPush
    public let oidc: JSONValue?

    enum CodingKeys: String, CodingKey {
        case service
        case role
        case instanceId = "instance_id"
        case displayName = "display_name"
        case protocolVersion = "protocol_version"
        case minProtocolVersion = "min_protocol_version"
        case serverVersion = "server_version"
        case storeApiPrefix = "store_api_prefix"
        case uiVersion = "ui_version"
        case assetManifestHash = "asset_manifest_hash"
        case schemaVersion = "schema_version"
        case minClientSchema = "min_client_schema"
        case basePath = "base_path"
        case authModes = "auth_modes"
        case capabilities
        case limits
        case push
        case oidc
    }
}

/// Optional JSON-pointer field projection and inline body-size cap for reads and queries.
public struct ReadProjectionOpts: Encodable, Equatable, Sendable {
    public var fields: [String]
    public var maxBodyBytes: UInt64?

    enum CodingKeys: String, CodingKey {
        case fields
        case maxBodyBytes = "max_body_bytes"
    }

    public init(fields: [String] = [], maxBodyBytes: UInt64? = nil) {
        self.fields = fields
        self.maxBodyBytes = maxBodyBytes
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        if !fields.isEmpty {
            try container.encode(fields, forKey: .fields)
        }
        try container.encodeIfPresent(maxBodyBytes, forKey: .maxBodyBytes)
    }
}

/// Request body for `POST /api/v1/read` variants returning `ReadEnvelope<T>`.
public enum ReadRequest: Encodable, Equatable, Sendable {
    case read(read: JSONValue, options: ReadProjectionOpts = ReadProjectionOpts())
    case tryReadTable(spec: JSONValue, read: JSONValue)

    private enum CodingKeys: String, CodingKey {
        case op
        case read
        case spec
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .read(read, options):
            try container.encode("read", forKey: .op)
            try container.encode(read, forKey: .read)
            try options.encode(to: encoder)
        case let .tryReadTable(spec, read):
            try container.encode("try_read_table", forKey: .op)
            try container.encode(spec, forKey: .spec)
            try container.encode(read, forKey: .read)
        }
    }
}

/// Request body for `POST /api/v1/read` with `op: "table_revs"`, returning `TableRevsResponse`.
public struct ReadTableRevsRequest: Encodable, Equatable, Sendable {
    public var tables: [String]

    private enum CodingKeys: String, CodingKey {
        case op
        case tables
    }

    public init(tables: [String]) {
        self.tables = tables
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode("table_revs", forKey: .op)
        try container.encode(tables, forKey: .tables)
    }
}

/// Request body for `POST /api/v1/table_revs` (matches server `deny_unknown_fields`).
public struct TableRevsRequest: Encodable, Equatable, Sendable {
    public var tables: [String]

    private enum CodingKeys: String, CodingKey {
        case tables
    }

    public init(tables: [String]) {
        self.tables = tables
    }
}

/// Envelope returned by `POST /api/v1/read` (`read` / `try_read_table`) and `POST /api/v1/query`.
public struct ReadEnvelope<T: Decodable & Sendable>: Decodable, Sendable {
    public let result: T
    public let bodyTruncated: Bool

    private enum CodingKeys: String, CodingKey {
        case result
        case bodyTruncated = "body_truncated"
    }

    public init(result: T, bodyTruncated: Bool = false) {
        self.result = result
        self.bodyTruncated = bodyTruncated
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        self.result = try container.decode(T.self, forKey: .result)
        self.bodyTruncated = try container.decodeIfPresent(Bool.self, forKey: .bodyTruncated) ?? false
    }
}

extension ReadEnvelope: Equatable where T: Equatable {}

/// Envelope returned by `POST /api/v1/table_revs` (preserving `{}` vs `null`).
public struct TableRevsResponse: Decodable, Equatable, Sendable {
    public let revs: [String: UInt64]?

    private enum CodingKeys: String, CodingKey {
        case revs
    }

    public init(revs: [String: UInt64]?) {
        self.revs = revs
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        if try container.decodeNil(forKey: .revs) {
            self.revs = nil
        } else {
            self.revs = try container.decode([String: UInt64].self, forKey: .revs)
        }
    }
}

/// Keyset query payload for `QueryRequest.taggedPage`.
public struct TaggedPageQuery: Encodable, Equatable, Sendable {
    public var tag: String
    public var requireTags: [String]
    public var exclusion: JSONValue?
    public var excludeOutEdgeKinds: [String]
    public var excludeOutEdgeToTagged: [JSONValue]
    public var beforeTs: Int64?
    public var beforeId: String?
    public var limit: UInt64?
    public var includeOutEdges: Bool
    public var includeTagEntries: Bool
    public var incomingSummary: JSONValue?

    private enum CodingKeys: String, CodingKey {
        case tag
        case requireTags = "require_tags"
        case exclusion
        case excludeOutEdgeKinds = "exclude_out_edge_kinds"
        case excludeOutEdgeToTagged = "exclude_out_edge_to_tagged"
        case beforeTs = "before_ts"
        case beforeId = "before_id"
        case limit
        case includeOutEdges = "include_out_edges"
        case includeTagEntries = "include_tag_entries"
        case incomingSummary = "incoming_summary"
    }

    public init(
        tag: String,
        requireTags: [String] = [],
        exclusion: JSONValue? = nil,
        excludeOutEdgeKinds: [String] = [],
        excludeOutEdgeToTagged: [JSONValue] = [],
        beforeTs: Int64? = nil,
        beforeId: String? = nil,
        limit: UInt64? = nil,
        includeOutEdges: Bool = false,
        includeTagEntries: Bool = false,
        incomingSummary: JSONValue? = nil
    ) {
        self.tag = tag
        self.requireTags = requireTags
        self.exclusion = exclusion
        self.excludeOutEdgeKinds = excludeOutEdgeKinds
        self.excludeOutEdgeToTagged = excludeOutEdgeToTagged
        self.beforeTs = beforeTs
        self.beforeId = beforeId
        self.limit = limit
        self.includeOutEdges = includeOutEdges
        self.includeTagEntries = includeTagEntries
        self.incomingSummary = incomingSummary
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(tag, forKey: .tag)
        if !requireTags.isEmpty {
            try container.encode(requireTags, forKey: .requireTags)
        }
        // Omit `exclusion` when nil so the server uses its default (not an Option on the wire).
        try container.encodeIfPresent(exclusion, forKey: .exclusion)
        if !excludeOutEdgeKinds.isEmpty {
            try container.encode(excludeOutEdgeKinds, forKey: .excludeOutEdgeKinds)
        }
        if !excludeOutEdgeToTagged.isEmpty {
            try container.encode(excludeOutEdgeToTagged, forKey: .excludeOutEdgeToTagged)
        }
        try container.encodeIfPresent(beforeTs, forKey: .beforeTs)
        try container.encodeIfPresent(beforeId, forKey: .beforeId)
        try container.encodeIfPresent(limit, forKey: .limit)
        if includeOutEdges {
            try container.encode(true, forKey: .includeOutEdges)
        }
        if includeTagEntries {
            try container.encode(true, forKey: .includeTagEntries)
        }
        try container.encodeIfPresent(incomingSummary, forKey: .incomingSummary)
    }
}

/// Subtree query payload for `QueryRequest.incomingTree`.
public struct IncomingTreeQuery: Encodable, Equatable, Sendable {
    public var rootId: String
    public var edgeKinds: [String]
    public var exclusion: JSONValue?
    public var beforeTs: Int64?
    public var beforeId: String?
    public var limit: UInt64?
    public var maxNodes: UInt64?
    public var includeTagEntries: Bool

    private enum CodingKeys: String, CodingKey {
        case rootId = "root_id"
        case edgeKinds = "edge_kinds"
        case exclusion
        case beforeTs = "before_ts"
        case beforeId = "before_id"
        case limit
        case maxNodes = "max_nodes"
        case includeTagEntries = "include_tag_entries"
    }

    public init(
        rootId: String,
        edgeKinds: [String] = [],
        exclusion: JSONValue? = nil,
        beforeTs: Int64? = nil,
        beforeId: String? = nil,
        limit: UInt64? = nil,
        maxNodes: UInt64? = nil,
        includeTagEntries: Bool = false
    ) {
        self.rootId = rootId
        self.edgeKinds = edgeKinds
        self.exclusion = exclusion
        self.beforeTs = beforeTs
        self.beforeId = beforeId
        self.limit = limit
        self.maxNodes = maxNodes
        self.includeTagEntries = includeTagEntries
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(rootId, forKey: .rootId)
        if !edgeKinds.isEmpty {
            try container.encode(edgeKinds, forKey: .edgeKinds)
        }
        try container.encodeIfPresent(exclusion, forKey: .exclusion)
        try container.encodeIfPresent(beforeTs, forKey: .beforeTs)
        try container.encodeIfPresent(beforeId, forKey: .beforeId)
        try container.encodeIfPresent(limit, forKey: .limit)
        try container.encodeIfPresent(maxNodes, forKey: .maxNodes)
        if includeTagEntries {
            try container.encode(true, forKey: .includeTagEntries)
        }
    }
}

/// Request body for `POST /api/v1/query`.
public enum QueryRequest: Encodable, Equatable, Sendable {
    case taggedPage(query: TaggedPageQuery, options: ReadProjectionOpts = ReadProjectionOpts())
    case incomingTree(query: IncomingTreeQuery, options: ReadProjectionOpts = ReadProjectionOpts())
    case activeNodesPage(
        afterId: String? = nil,
        limit: UInt64? = nil,
        options: ReadProjectionOpts = ReadProjectionOpts()
    )

    private enum CodingKeys: String, CodingKey {
        case op
        case query
        case afterId = "after_id"
        case limit
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .taggedPage(query, options):
            try container.encode("tagged_page", forKey: .op)
            try container.encode(query, forKey: .query)
            try options.encode(to: encoder)
        case let .incomingTree(query, options):
            try container.encode("incoming_tree", forKey: .op)
            try container.encode(query, forKey: .query)
            try options.encode(to: encoder)
        case let .activeNodesPage(afterId, limit, options):
            try container.encode("active_nodes_page", forKey: .op)
            try container.encodeIfPresent(afterId, forKey: .afterId)
            try container.encodeIfPresent(limit, forKey: .limit)
            try options.encode(to: encoder)
        }
    }
}

/// Response wrapper for weak-ETag-cached read endpoints (`headers` are lowercase-keyed).
public struct CachedResponse<T: Sendable>: Sendable {
    public let data: T
    public let fromCache: Bool
    public let etag: String?
    public let headers: [String: String]

    public init(data: T, fromCache: Bool, etag: String?, headers: [String: String]) {
        self.data = data
        self.fromCache = fromCache
        self.etag = etag
        self.headers = headers
    }

    public func header(_ name: String) -> String? {
        headers[name.lowercased()]
    }
}

extension CachedResponse: Equatable where T: Equatable {}

/// Provenance tag accepted on `POST /api/v1/commit`.
public enum CommitProvenance: String, Codable, CaseIterable, Equatable, Sendable {
    case untrustedData = "untrusted_data"
    case request = "request"
    case directive = "directive"
}

/// Caller privilege tier accepted on `POST /api/v1/commit`.
public enum CommitPrivilege: String, Codable, CaseIterable, Equatable, Sendable {
    case none = "none"
    case admin = "admin"
    case owner = "owner"
}

/// Request body for `POST /api/v1/commit` (matches server `deny_unknown_fields`).
public struct CommitRequest: Encodable, Equatable, Sendable {
    public var caller: String?
    public var preconditions: [JSONValue]
    public var ops: [JSONValue]
    public var clientOpId: String?
    public var requestHash: String?
    public var delegatedTags: [String]
    public var initiatingPrincipal: String?
    public var provenance: CommitProvenance?
    public var wakeToken: String?
    public var callerPrivilege: CommitPrivilege?

    private enum CodingKeys: String, CodingKey {
        case caller
        case preconditions
        case ops
        case clientOpId = "client_op_id"
        case requestHash = "request_hash"
        case delegatedTags = "delegated_tags"
        case initiatingPrincipal = "initiating_principal"
        case provenance
        case wakeToken = "wake_token"
        case callerPrivilege = "caller_privilege"
    }

    public init(
        ops: [JSONValue],
        preconditions: [JSONValue] = [],
        caller: String? = nil,
        clientOpId: String? = nil,
        requestHash: String? = nil,
        delegatedTags: [String] = [],
        initiatingPrincipal: String? = nil,
        provenance: CommitProvenance? = nil,
        wakeToken: String? = nil,
        callerPrivilege: CommitPrivilege? = nil
    ) {
        self.caller = caller
        self.preconditions = preconditions
        self.ops = ops
        self.clientOpId = clientOpId
        self.requestHash = requestHash
        self.delegatedTags = delegatedTags
        self.initiatingPrincipal = initiatingPrincipal
        self.provenance = provenance
        self.wakeToken = wakeToken
        self.callerPrivilege = callerPrivilege
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encodeIfPresent(caller, forKey: .caller)
        if !preconditions.isEmpty {
            try container.encode(preconditions, forKey: .preconditions)
        }
        try container.encode(ops, forKey: .ops)
        try container.encodeIfPresent(clientOpId, forKey: .clientOpId)
        try container.encodeIfPresent(requestHash, forKey: .requestHash)
        if !delegatedTags.isEmpty {
            try container.encode(delegatedTags, forKey: .delegatedTags)
        }
        try container.encodeIfPresent(initiatingPrincipal, forKey: .initiatingPrincipal)
        try container.encodeIfPresent(provenance, forKey: .provenance)
        try container.encodeIfPresent(wakeToken, forKey: .wakeToken)
        try container.encodeIfPresent(callerPrivilege, forKey: .callerPrivilege)
    }
}

/// Single event record emitted in `CommitResult.events` and SSE `event: store_event`.
public struct StoreEvent: Codable, Equatable, Sendable {
    public let seq: UInt64
    public let kind: String
    public let actor: String
    public let target: String
    public let payload: JSONValue
    public let createdAt: Int64
    public let clientOpId: String?

    private enum CodingKeys: String, CodingKey {
        case seq
        case kind
        case actor
        case target
        case payload
        case createdAt = "created_at"
        case clientOpId = "client_op_id"
    }
}

/// JSON body returned by `POST /api/v1/commit`.
public struct CommitResult: Decodable, Equatable, Sendable {
    public let nodes: [JSONValue]
    public let edges: [JSONValue]
    public let tableRows: [JSONValue]
    public let deletedRows: [JSONValue]
    public let events: [StoreEvent]
    public let headSeq: UInt64
    public let clientOpId: String?
    public let deduped: Bool
    public let outcomeTruncated: Bool

    private enum CodingKeys: String, CodingKey {
        case nodes
        case edges
        case tableRows = "table_rows"
        case deletedRows = "deleted_rows"
        case events
        case headSeq = "head_seq"
        case clientOpId = "client_op_id"
        case deduped
        case outcomeTruncated = "outcome_truncated"
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        self.nodes = try container.decode([JSONValue].self, forKey: .nodes)
        self.edges = try container.decode([JSONValue].self, forKey: .edges)
        self.tableRows = try container.decodeIfPresent([JSONValue].self, forKey: .tableRows) ?? []
        self.deletedRows = try container.decodeIfPresent([JSONValue].self, forKey: .deletedRows) ?? []
        self.events = try container.decode([StoreEvent].self, forKey: .events)
        self.headSeq = try container.decode(UInt64.self, forKey: .headSeq)
        self.clientOpId = try container.decodeIfPresent(String.self, forKey: .clientOpId)
        self.deduped = try container.decodeIfPresent(Bool.self, forKey: .deduped) ?? false
        self.outcomeTruncated = try container.decodeIfPresent(Bool.self, forKey: .outcomeTruncated) ?? false
    }
}

/// Response wrapper returned by `StoreHttpClient.commit` (`headers` are lowercase-keyed).
public struct CommitResponse: Equatable, Sendable {
    public let data: CommitResult
    public let clientOpId: String
    public let headers: [String: String]

    public func header(_ name: String) -> String? {
        headers[name.lowercased()]
    }
}

/// Metadata JSON returned by `POST /api/v1/blobs` and `PUT /api/v1/blobs/{sha256}`.
public struct BlobMeta: Codable, Equatable, Sendable {
    public let id: String
    public let sha256: String
    public let mimeType: String
    public let sizeBytes: UInt64
    public let created: Bool

    private enum CodingKeys: String, CodingKey {
        case id
        case sha256
        case mimeType = "mime_type"
        case sizeBytes = "size_bytes"
        case created
    }
}

/// Payload returned by `StoreHttpClient.getBlob`.
public struct BlobResponse: Equatable, Sendable {
    public let data: Data
    public let contentType: String
    public let etag: String?
    public let headers: [String: String]

    public func header(_ name: String) -> String? {
        headers[name.lowercased()]
    }
}

/// SSE watch filter serialized into the `filter` query parameter.
public struct WatchFilter: Encodable, Equatable, Sendable {
    public var includePrefixes: [String]
    public var excludePrefixes: [String]
    public var includeTags: [String]
    public var excludeTags: [String]

    private enum CodingKeys: String, CodingKey {
        case includePrefixes = "include_prefixes"
        case excludePrefixes = "exclude_prefixes"
        case includeTags = "include_tags"
        case excludeTags = "exclude_tags"
    }

    public init(
        includePrefixes: [String] = [],
        excludePrefixes: [String] = [],
        includeTags: [String] = [],
        excludeTags: [String] = []
    ) {
        self.includePrefixes = includePrefixes
        self.excludePrefixes = excludePrefixes
        self.includeTags = includeTags
        self.excludeTags = excludeTags
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        if !includePrefixes.isEmpty {
            try container.encode(includePrefixes, forKey: .includePrefixes)
        }
        if !excludePrefixes.isEmpty {
            try container.encode(excludePrefixes, forKey: .excludePrefixes)
        }
        if !includeTags.isEmpty {
            try container.encode(includeTags, forKey: .includeTags)
        }
        if !excludeTags.isEmpty {
            try container.encode(excludeTags, forKey: .excludeTags)
        }
    }
}

/// Mutually exclusive SSE filter encoding so JSON `filter` can never overwrite
/// `include_*` / `exclude_*` query parameters in `plugins/store_http`.
public enum EventStreamFilter: Equatable, Sendable {
    case none
    case params(
        includePrefixes: [String] = [],
        excludePrefixes: [String] = [],
        includeTags: [String] = [],
        excludeTags: [String] = []
    )
    case json(WatchFilter)
}

/// Wire-exact query parameters accepted by `GET /api/v1/events`.
public struct EventStreamQuery: Equatable, Sendable {
    public var sinceSeq: UInt64?
    public var storeUid: String?
    public var schemaVersion: UInt64?
    public var handles: [String]
    public var filter: EventStreamFilter

    public init(
        sinceSeq: UInt64? = nil,
        storeUid: String? = nil,
        schemaVersion: UInt64? = nil,
        handles: [String] = [],
        filter: EventStreamFilter = .none
    ) {
        self.sinceSeq = sinceSeq
        self.storeUid = storeUid
        self.schemaVersion = schemaVersion
        self.handles = handles
        self.filter = filter
    }
}

/// Payload of SSE `event: hello` (intentionally emitted without `id:`).
public struct SseHelloPayload: Decodable, Equatable, Sendable {
    public let storeUid: String
    public let schemaVersion: UInt64
    public let headSeq: UInt64
    public let eventsFloorSeq: UInt64
    public let revEpoch: String

    private enum CodingKeys: String, CodingKey {
        case storeUid = "store_uid"
        case schemaVersion = "schema_version"
        case headSeq = "head_seq"
        case eventsFloorSeq = "events_floor_seq"
        case revEpoch = "rev_epoch"
    }
}

/// Payload of SSE `event: resync`.
public struct SseResyncPayload: Decodable, Equatable, Sendable {
    public let storeUid: String
    public let schemaVersion: UInt64
    public let revEpoch: String
    public let requestedSince: UInt64
    public let headSeq: UInt64
    public let eventsFloorSeq: UInt64
    public let maxGap: UInt64
    public let reason: ResyncReason

    private enum CodingKeys: String, CodingKey {
        case storeUid = "store_uid"
        case schemaVersion = "schema_version"
        case revEpoch = "rev_epoch"
        case requestedSince = "requested_since"
        case headSeq = "head_seq"
        case eventsFloorSeq = "events_floor_seq"
        case maxGap = "max_gap"
        case reason
    }
}

/// Payload of SSE `event: heartbeat`.
public struct SseHeartbeatPayload: Decodable, Equatable, Sendable {
    public let headSeq: UInt64

    private enum CodingKeys: String, CodingKey {
        case headSeq = "head_seq"
    }
}

/// Callbacks and parameters for `StoreHttpClient.openEventStream`.
public struct EventStreamOptions: Sendable {
    public var lastEventId: String?
    public var query: EventStreamQuery
    public var onOpen: (@Sendable () -> Void)?
    public var onHello: (@Sendable (SseHelloPayload) -> Void)?
    public var onEvent: (@Sendable (StoreEvent, String) -> Void)?
    public var onResync: (@Sendable (ResyncReason, SseResyncPayload) -> Void)?
    public var onHeartbeat: (@Sendable (SseHeartbeatPayload) -> Void)?
    public var onError: (@Sendable (any Error, Bool) -> Void)?

    public init(
        lastEventId: String? = nil,
        query: EventStreamQuery = EventStreamQuery(),
        onOpen: (@Sendable () -> Void)? = nil,
        onHello: (@Sendable (SseHelloPayload) -> Void)? = nil,
        onEvent: (@Sendable (StoreEvent, String) -> Void)? = nil,
        onResync: (@Sendable (ResyncReason, SseResyncPayload) -> Void)? = nil,
        onHeartbeat: (@Sendable (SseHeartbeatPayload) -> Void)? = nil,
        onError: (@Sendable (any Error, Bool) -> Void)? = nil
    ) {
        self.lastEventId = lastEventId
        self.query = query
        self.onOpen = onOpen
        self.onHello = onHello
        self.onEvent = onEvent
        self.onResync = onResync
        self.onHeartbeat = onHeartbeat
        self.onError = onError
    }
}

private struct ApiErrorEnvelope: Decodable {
    let code: String?
    let error: String?
    let funcName: String?

    private enum CodingKeys: String, CodingKey {
        case code
        case error
        case funcName = "func"
    }
}

private struct HelloVersionProbe: Decodable {
    let service: String?
    let protocolVersion: JSONValue?
    let minProtocolVersion: JSONValue?

    private enum CodingKeys: String, CodingKey {
        case service
        case protocolVersion = "protocol_version"
        case minProtocolVersion = "min_protocol_version"
    }
}

// MARK: - Transport & Redirect Refusal

/// `URLSessionTaskDelegate` that unconditionally refuses every HTTP `3xx` redirect so
/// Bearer tokens and principal headers can never leak across origins or downgrades.
public final class StoreNoRedirectDelegate: NSObject, URLSessionTaskDelegate, Sendable {
    public override init() {
        super.init()
    }

    public func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest
    ) async -> URLRequest? {
        nil
    }
}

/// Abstract unary + streaming HTTP transport used by `StoreHttpClient`.
public protocol StoreHttpTransport: Sendable {
    func data(for request: URLRequest) async throws -> (Data, HTTPURLResponse)
    func stream(for request: URLRequest) async throws -> (HTTPURLResponse, AsyncThrowingStream<Data, any Error>)
    /// Cancels and tears down any underlying session state when a client is cleared.
    func invalidate()
}

/// Ephemeral, cacheless, cookieless `URLSession` transport backed by `URLSession.data(for:delegate:)`
/// and raw `URLSession.bytes(for:delegate:)` with `StoreNoRedirectDelegate`.
public final class URLSessionStoreTransport: StoreHttpTransport, @unchecked Sendable {
    private let lock = NSLock()
    private let protocolClasses: [AnyClass]?
    private let redirectDelegate = StoreNoRedirectDelegate()
    private var session: URLSession?

    public init(protocolClasses: [AnyClass]? = nil) {
        self.protocolClasses = protocolClasses
    }

    deinit {
        session?.invalidateAndCancel()
    }

    /// Creates an isolated ephemeral configuration with zero `URLCache`, zero cookie storage,
    /// and zero credential storage so tokens and responses cannot leak across stores.
    public static func makeSessionConfiguration(
        protocolClasses: [AnyClass]? = nil
    ) -> URLSessionConfiguration {
        let config = URLSessionConfiguration.ephemeral
        config.httpShouldSetCookies = false
        config.httpCookieAcceptPolicy = .never
        config.httpCookieStorage = nil
        config.urlCache = nil
        config.urlCredentialStorage = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        #if canImport(Darwin)
        config.waitsForConnectivity = false
        #endif
        if let protocolClasses {
            config.protocolClasses = protocolClasses
        }
        return config
    }

    private func currentSession() -> URLSession {
        lock.withLock {
            if let existing = session {
                return existing
            }
            let config = Self.makeSessionConfiguration(protocolClasses: protocolClasses)
            let created = URLSession(configuration: config, delegate: redirectDelegate, delegateQueue: nil)
            session = created
            return created
        }
    }

    public func invalidate() {
        let old = lock.withLock { () -> URLSession? in
            let current = session
            session = nil
            return current
        }
        old?.invalidateAndCancel()
    }

    public func data(for request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let active = currentSession()
        do {
            let (body, response) = try await active.data(for: request, delegate: redirectDelegate)
            guard let http = response as? HTTPURLResponse else {
                throw HTTPTransportError.network("Invalid HTTP response.")
            }
            return (body, http)
        } catch {
            throw HTTPTransportError.classify(error)
        }
    }

    public func stream(
        for request: URLRequest
    ) async throws -> (HTTPURLResponse, AsyncThrowingStream<Data, any Error>) {
        let active = currentSession()
        let asyncBytes: URLSession.AsyncBytes
        let response: URLResponse
        do {
            (asyncBytes, response) = try await active.bytes(for: request, delegate: redirectDelegate)
        } catch {
            throw HTTPTransportError.classify(error)
        }
        guard let http = response as? HTTPURLResponse else {
            asyncBytes.task.cancel()
            throw HTTPTransportError.network("Invalid HTTP response.")
        }
        if (300..<400).contains(http.statusCode) && http.statusCode != 304 {
            asyncBytes.task.cancel()
            let empty = AsyncThrowingStream<Data, any Error> { $0.finish() }
            return (http, empty)
        }

        let urlTask = asyncBytes.task
        let chunks = AsyncThrowingStream<Data, any Error> { continuation in
            let reader = Task {
                var buffer = Data()
                buffer.reserveCapacity(4096)
                do {
                    // Read raw bytes instead of `AsyncBytes.lines`, which skips blank SSE delimiters.
                    for try await byte in asyncBytes {
                        buffer.append(byte)
                        if byte == 0x0A || byte == 0x0D || buffer.count >= 4096 {
                            continuation.yield(buffer)
                            buffer.removeAll(keepingCapacity: true)
                        }
                    }
                    if !buffer.isEmpty {
                        continuation.yield(buffer)
                    }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: HTTPTransportError.classify(error))
                }
            }
            continuation.onTermination = { _ in
                reader.cancel()
                urlTask.cancel()
            }
        }
        return (http, chunks)
    }
}

// MARK: - Pure SSE Frame Parser

/// Single parsed SSE frame dispatched on a blank line.
public struct SSEFrame: Equatable, Sendable {
    public let event: String
    public let id: String?
    public let data: String

    public init(event: String, id: String?, data: String) {
        self.event = event
        self.id = id
        self.data = data
    }
}

/// Bounded, incremental byte-level SSE parser safe across split UTF-8 sequences,
/// split `CRLF` / `LF` / `CR` line endings, optional leading UTF-8 BOM, and multi-line `data:`.
public struct SSEFrameParser: Sendable {
    public let maxFrameBytes: Int

    private var bomState: UInt8 = 0 // 0=start, 1=saw EF, 2=saw EF BB, 3=done
    private var pendingCR = false
    private var lineBuffer: [UInt8] = []
    private var frameBytes = 0
    private var currentEvent = ""
    private var pendingId: String?
    private var dataLines: [String] = []

    public init(maxFrameBytes: Int = StoreHttpProtocol.defaultMaxSSEFrameBytes) {
        self.maxFrameBytes = max(1, maxFrameBytes)
    }

    public mutating func feed(_ chunk: Data) throws -> [SSEFrame] {
        var frames: [SSEFrame] = []
        for byte in chunk {
            if bomState < 3 {
                switch (bomState, byte) {
                case (0, 0xEF):
                    bomState = 1
                    continue
                case (1, 0xBB):
                    bomState = 2
                    continue
                case (2, 0xBF):
                    bomState = 3
                    continue
                case (1, _):
                    bomState = 3
                    try processByte(0xEF, into: &frames)
                case (2, _):
                    bomState = 3
                    try processByte(0xEF, into: &frames)
                    try processByte(0xBB, into: &frames)
                default:
                    bomState = 3
                }
            }
            try processByte(byte, into: &frames)
        }
        return frames
    }

    private mutating func processByte(_ byte: UInt8, into frames: inout [SSEFrame]) throws {
        if pendingCR {
            pendingCR = false
            if byte == 0x0A {
                return
            }
        }
        if byte == 0x0D {
            pendingCR = true
            try finishLine(into: &frames)
            return
        }
        if byte == 0x0A {
            try finishLine(into: &frames)
            return
        }
        if lineBuffer.count + frameBytes >= maxFrameBytes {
            resetFrame()
            throw StoreClientError.sseFrameTooLarge(limit: maxFrameBytes)
        }
        lineBuffer.append(byte)
    }

    private mutating func finishLine(into frames: inout [SSEFrame]) throws {
        if lineBuffer.isEmpty {
            if !dataLines.isEmpty {
                frames.append(SSEFrame(
                    event: currentEvent,
                    id: pendingId,
                    data: dataLines.joined(separator: "\n")
                ))
            }
            resetFrame()
            return
        }

        // Ignore SSE comments (such as `:keepalive`) without inflating `frameBytes`.
        if lineBuffer[0] == 0x3A {
            lineBuffer.removeAll(keepingCapacity: true)
            return
        }

        let fieldSlice: ArraySlice<UInt8>
        let valueSlice: ArraySlice<UInt8>
        if let colonIndex = lineBuffer.firstIndex(of: 0x3A) {
            fieldSlice = lineBuffer[..<colonIndex]
            var valueStart = colonIndex + 1
            if valueStart < lineBuffer.endIndex && lineBuffer[valueStart] == 0x20 {
                valueStart += 1
            }
            valueSlice = lineBuffer[valueStart...]
        } else {
            fieldSlice = lineBuffer[...]
            valueSlice = []
        }
        guard let field = String(bytes: fieldSlice, encoding: .utf8),
              let value = String(bytes: valueSlice, encoding: .utf8) else {
            resetFrame()
            throw StoreClientError.invalidSSEUTF8
        }
        lineBuffer.removeAll(keepingCapacity: true)

        switch field {
        case "data":
            let added = value.utf8.count + (dataLines.isEmpty ? 0 : 1)
            if frameBytes + added > maxFrameBytes {
                resetFrame()
                throw StoreClientError.sseFrameTooLarge(limit: maxFrameBytes)
            }
            frameBytes += added
            dataLines.append(value)
        case "event":
            let delta = value.utf8.count - currentEvent.utf8.count
            if frameBytes + delta > maxFrameBytes {
                resetFrame()
                throw StoreClientError.sseFrameTooLarge(limit: maxFrameBytes)
            }
            frameBytes += delta
            currentEvent = value
        case "id":
            // Ignore `id` fields containing NUL or control/non-ASCII bytes unsafe for HTTP headers.
            if value.utf8.allSatisfy({ (0x20...0x7E).contains($0) }) {
                let prevLen = pendingId?.utf8.count ?? 0
                let delta = value.utf8.count - prevLen
                if frameBytes + delta > maxFrameBytes {
                    resetFrame()
                    throw StoreClientError.sseFrameTooLarge(limit: maxFrameBytes)
                }
                frameBytes += delta
                pendingId = value
            }
        default:
            break
        }
    }

    private mutating func resetFrame() {
        lineBuffer.removeAll(keepingCapacity: false)
        frameBytes = 0
        currentEvent = ""
        pendingId = nil
        dataLines.removeAll(keepingCapacity: false)
    }
}

// MARK: - Bounded O(1) LRU Weak-ETag Cache

final class StoreETagCache {
    struct Entry {
        let etag: String
        let body: Data
    }

    private final class Node {
        let key: String
        var entry: Entry
        var prev: Node?
        var next: Node?

        init(key: String, entry: Entry) {
            self.key = key
            self.entry = entry
        }
    }

    let capacity: Int
    private var nodes: [String: Node] = [:]
    private var head: Node? // least recently used
    private var tail: Node? // most recently used

    init(capacity: Int) {
        self.capacity = max(0, capacity)
    }

    var count: Int { nodes.count }

    func peek(_ key: String) -> Entry? {
        nodes[key]?.entry
    }

    func put(_ key: String, entry: Entry) {
        guard capacity > 0 else { return }
        if let existing = nodes[key] {
            existing.entry = entry
            moveToTail(existing)
            return
        }
        let node = Node(key: key, entry: entry)
        nodes[key] = node
        appendToTail(node)
        while nodes.count > capacity, let oldest = head {
            removeNode(oldest)
            nodes.removeValue(forKey: oldest.key)
        }
    }

    func remove(_ key: String) {
        guard let node = nodes.removeValue(forKey: key) else { return }
        removeNode(node)
    }

    func removeAll() {
        var cursor = head
        while let node = cursor {
            let next = node.next
            node.prev = nil
            node.next = nil
            cursor = next
        }
        head = nil
        tail = nil
        nodes.removeAll(keepingCapacity: false)
    }

    private func appendToTail(_ node: Node) {
        node.prev = tail
        node.next = nil
        if let currentTail = tail {
            currentTail.next = node
        } else {
            head = node
        }
        tail = node
    }

    private func removeNode(_ node: Node) {
        if let prev = node.prev {
            prev.next = node.next
        } else {
            head = node.next
        }
        if let next = node.next {
            next.prev = node.prev
        } else {
            tail = node.prev
        }
        node.prev = nil
        node.next = nil
    }

    private func moveToTail(_ node: Node) {
        guard tail !== node else { return }
        removeNode(node)
        appendToTail(node)
    }

    deinit {
        removeAll()
    }
}

// MARK: - Validation & Wire Helpers

enum StoreWire {
    private static let hexUpper = Array("0123456789ABCDEF".utf8)

    static func makeEncoder() -> JSONEncoder {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return encoder
    }

    static func encode<T: Encodable>(_ value: T) throws -> Data {
        do {
            return try makeEncoder().encode(value)
        } catch {
            throw StoreClientError.encodingFailed(String(describing: error))
        }
    }

    static func decode<T: Decodable>(_ type: T.Type, from data: Data) throws -> T {
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw StoreClientError.decodingFailed(String(describing: error))
        }
    }

    /// Validates `storeId` against `^[a-z0-9][a-z0-9_-]{0,31}$`.
    static func isValidStoreId(_ value: String) -> Bool {
        let bytes = value.utf8
        guard (1...32).contains(bytes.count), let first = bytes.first else {
            return false
        }
        guard isLowerASCIIAlnum(first) else { return false }
        for byte in bytes.dropFirst() {
            if !isLowerASCIIAlnum(byte) && byte != 0x5F && byte != 0x2D {
                return false
            }
        }
        return true
    }

    /// Validates and trims a Bearer token to non-empty visible ASCII (`0x21...0x7E`),
    /// matching `plugins/store_http` `HeaderValue::to_str` and whitespace/control checks.
    static func validateBearerToken(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.allSatisfy({ (0x21...0x7E).contains($0) }) else {
            throw StoreClientError.invalidToken
        }
        return trimmed
    }

    /// Validates an optional `x-impromptu-principal` (`human:<id>` or `agent:<id>`).
    static func validatePrincipal(_ raw: String?) throws -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              trimmed != "store",
              trimmed.utf8.allSatisfy({ (0x21...0x7E).contains($0) }) else {
            throw StoreClientError.invalidPrincipal(raw)
        }
        let suffix: Substring
        if trimmed.hasPrefix("human:") {
            suffix = trimmed.dropFirst(6)
        } else if trimmed.hasPrefix("agent:") {
            suffix = trimmed.dropFirst(6)
        } else {
            throw StoreClientError.invalidPrincipal(raw)
        }
        guard !suffix.isEmpty else {
            throw StoreClientError.invalidPrincipal(raw)
        }
        return trimmed
    }

    /// Validates a 64-character lowercase hex SHA-256 digest matching `leases_blobs.rs`.
    static func validateSHA256Hex(_ raw: String) throws -> String {
        let bytes = raw.utf8
        guard bytes.count == 64,
              bytes.allSatisfy({ (0x30...0x39).contains($0) || (0x61...0x66).contains($0) }) else {
            throw StoreClientError.invalidBlobDigest(raw)
        }
        return raw
    }

    static func validateVisibleASCIIHeader(_ raw: String, name: String) throws -> String {
        guard raw.utf8.allSatisfy({ (0x20...0x7E).contains($0) }) else {
            throw StoreClientError.invalidHeaderValue(name)
        }
        return raw
    }

    /// Strict RFC 3986 percent-encoding (unreserved `A-Za-z0-9-._~` only).
    /// Encodes `+` as `%2B` so `plugins/store_http` form-style decoding never turns `+` into space.
    static func percentEncodeRFC3986(_ value: String) -> String {
        var out: [UInt8] = []
        out.reserveCapacity(value.utf8.count)
        for byte in value.utf8 {
            let unreserved = (0x41...0x5A).contains(byte)
                || (0x61...0x7A).contains(byte)
                || (0x30...0x39).contains(byte)
                || byte == 0x2D || byte == 0x2E || byte == 0x5F || byte == 0x7E
            if unreserved {
                out.append(byte)
            } else {
                out.append(0x25)
                out.append(hexUpper[Int(byte >> 4)])
                out.append(hexUpper[Int(byte & 0x0F)])
            }
        }
        return String(decoding: out, as: UTF8.self)
    }

    static func encodeSortedQuery(_ params: [String: String]) -> String {
        guard !params.isEmpty else { return "" }
        let pairs = params.keys.sorted().map { key in
            "\(percentEncodeRFC3986(key))=\(percentEncodeRFC3986(params[key] ?? ""))"
        }
        return "?" + pairs.joined(separator: "&")
    }

    static func buildEventStreamQuery(
        _ query: EventStreamQuery,
        hasLastEventId: Bool
    ) throws -> String {
        var params: [String: String] = [:]
        if !hasLastEventId, let sinceSeq = query.sinceSeq {
            params["since_seq"] = String(sinceSeq)
        }
        if let storeUid = query.storeUid, !storeUid.isEmpty {
            params["store_uid"] = storeUid
        }
        if let schemaVersion = query.schemaVersion {
            params["schema_version"] = String(schemaVersion)
        }
        if !query.handles.isEmpty {
            params["handles"] = query.handles.joined(separator: ",")
        }
        switch query.filter {
        case .none:
            break
        case let .params(includePrefixes, excludePrefixes, includeTags, excludeTags):
            if !includePrefixes.isEmpty {
                params["include_prefixes"] = includePrefixes.joined(separator: ",")
            }
            if !excludePrefixes.isEmpty {
                params["exclude_prefixes"] = excludePrefixes.joined(separator: ",")
            }
            if !includeTags.isEmpty {
                params["include_tags"] = includeTags.joined(separator: ",")
            }
            if !excludeTags.isEmpty {
                params["exclude_tags"] = excludeTags.joined(separator: ",")
            }
        case let .json(watchFilter):
            let encoded = try encode(watchFilter)
            params["filter"] = String(decoding: encoded, as: UTF8.self)
        }
        return encodeSortedQuery(params)
    }

    /// Strips optional case-sensitive `W/` and outer quotes, matching `etag.rs`.
    static func stripETagQuotes(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespaces)
        let quoted = trimmed.hasPrefix("W/") ? trimmed.dropFirst(2) : trimmed[...]
        guard quoted.count >= 2, quoted.first == "\"", quoted.last == "\"" else {
            return nil
        }
        let inner = quoted.dropFirst().dropLast()
        guard !inner.contains("\"") else { return nil }
        return String(inner)
    }

    static func weakETagsMatch(_ lhs: String, _ rhs: String) -> Bool {
        guard let left = stripETagQuotes(lhs), let right = stripETagQuotes(rhs) else {
            return false
        }
        return left == right
    }

    static func hasNoStoreDirective(_ cacheControl: String?) -> Bool {
        guard let cacheControl else { return false }
        for part in cacheControl.split(separator: ",") {
            let token = part.trimmingCharacters(in: .whitespaces).lowercased()
            if token == "no-store" {
                return true
            }
        }
        return false
    }

    static func lowercaseHeaders(_ response: HTTPURLResponse) -> [String: String] {
        var headers: [String: String] = [:]
        headers.reserveCapacity(response.allHeaderFields.count)
        for (rawKey, rawVal) in response.allHeaderFields {
            if let key = rawKey as? String {
                headers[key.lowercased()] = String(describing: rawVal)
            }
        }
        return headers
    }

    static func parseProtocolVersionHeader(_ headers: [String: String]) -> UInt32? {
        guard let raw = headers[StoreHttpProtocol.protocolVersionHeader]?
            .trimmingCharacters(in: .whitespaces),
              !raw.isEmpty,
              raw.utf8.allSatisfy({ (0x30...0x39).contains($0) }),
              let parsed = UInt32(raw),
              parsed > 0 else {
            return nil
        }
        return parsed
    }

    static func redact(_ text: String, token: String?) -> String {
        guard let token, !token.isEmpty else { return text }
        return text.replacingOccurrences(of: token, with: "<redacted>")
    }

    static func defaultNowMs() -> UInt64 {
        DispatchTime.now().uptimeNanoseconds / 1_000_000
    }

    static func defaultSleep(milliseconds: UInt64) async throws {
        if milliseconds == 0 {
            try Task.checkCancellation()
            return
        }
        let (nanos, overflow) = milliseconds.multipliedReportingOverflow(by: 1_000_000)
        try await Task.sleep(nanoseconds: overflow ? UInt64.max : nanos)
    }

    private static func isLowerASCIIAlnum(_ byte: UInt8) -> Bool {
        (0x61...0x7A).contains(byte) || (0x30...0x39).contains(byte)
    }
}

// MARK: - Event Stream Handle

/// Handle for an active SSE subscription opened by `StoreHttpClient.openEventStream`.
public final class StoreEventStream: @unchecked Sendable {
    private let lock = NSLock()
    private var closedFlag = false
    private var lastIdValue: String
    private var task: Task<StoreHttpError?, Never>?

    init(initialLastEventId: String, closed: Bool = false) {
        self.lastIdValue = initialLastEventId
        self.closedFlag = closed
    }

    public var isClosed: Bool {
        lock.withLock { closedFlag }
    }

    public var lastEventId: String {
        lock.withLock { lastIdValue }
    }

    func setLastEventId(_ value: String) {
        lock.withLock { lastIdValue = value }
    }

    func markClosed() {
        lock.withLock { closedFlag = true }
    }

    func attach(_ newTask: Task<StoreHttpError?, Never>) {
        let shouldCancel = lock.withLock { () -> Bool in
            task = newTask
            return closedFlag
        }
        if shouldCancel {
            newTask.cancel()
        }
    }

    /// Cancels the underlying SSE task immediately (idempotent).
    public func close() {
        let running = lock.withLock { () -> Task<StoreHttpError?, Never>? in
            closedFlag = true
            return task
        }
        running?.cancel()
    }

    /// Awaits stream completion, returning the fatal `StoreHttpError`, or `nil` on clean
    /// close, cancellation, or a fatal non-HTTP transport error such as
    /// `HTTPTransportError.tlsFailed` (reported via `EventStreamOptions.onError` with
    /// `fatal == true`). Cancelling the awaiting `Task` closes the stream cleanly.
    public func wait() async -> StoreHttpError? {
        let running = lock.withLock { task }
        guard let running else { return nil }
        return await withTaskCancellationHandler {
            await running.value
        } onCancel: {
            self.close()
        }
    }
}

// MARK: - Client Options

/// Configuration for a single `StoreHttpClient`.
public struct StoreHttpClientOptions: Sendable, CustomDebugStringConvertible {
    public var serverURL: NormalizedServerURL
    public var auth: StoreAuth
    public var principal: String?
    public var protocolVersion: UInt32
    public var maxCacheEntries: Int
    public var retryMs: UInt64
    public var maxRetryMs: UInt64
    public var minHealthyStreamMs: UInt64
    public var requestTimeoutSeconds: TimeInterval
    public var sseIdleTimeoutSeconds: TimeInterval
    public var maxSSEFrameBytes: Int
    public var random: @Sendable () -> Double
    public var nowMs: @Sendable () -> UInt64
    public var sleep: @Sendable (UInt64) async throws -> Void
    public var transport: (any StoreHttpTransport)?

    public init(
        serverURL: NormalizedServerURL,
        auth: StoreAuth = .none,
        principal: String? = nil,
        protocolVersion: UInt32 = StoreHttpProtocol.protocolVersion,
        maxCacheEntries: Int = StoreHttpProtocol.defaultMaxCacheEntries,
        retryMs: UInt64 = StoreHttpProtocol.defaultRetryMs,
        maxRetryMs: UInt64 = StoreHttpProtocol.defaultMaxRetryMs,
        minHealthyStreamMs: UInt64 = StoreHttpProtocol.defaultMinHealthyStreamMs,
        requestTimeoutSeconds: TimeInterval = StoreHttpProtocol.defaultRequestTimeoutSeconds,
        sseIdleTimeoutSeconds: TimeInterval = StoreHttpProtocol.defaultSSEIdleTimeoutSeconds,
        maxSSEFrameBytes: Int = StoreHttpProtocol.defaultMaxSSEFrameBytes,
        random: @escaping @Sendable () -> Double = { Double.random(in: 0..<1) },
        nowMs: (@Sendable () -> UInt64)? = nil,
        sleep: (@Sendable (UInt64) async throws -> Void)? = nil,
        transport: (any StoreHttpTransport)? = nil
    ) {
        self.serverURL = serverURL
        self.auth = auth
        self.principal = principal
        self.protocolVersion = protocolVersion
        self.maxCacheEntries = maxCacheEntries
        self.retryMs = retryMs
        self.maxRetryMs = maxRetryMs
        self.minHealthyStreamMs = minHealthyStreamMs
        self.requestTimeoutSeconds = requestTimeoutSeconds
        self.sseIdleTimeoutSeconds = sseIdleTimeoutSeconds
        self.maxSSEFrameBytes = maxSSEFrameBytes
        self.random = random
        self.nowMs = nowMs ?? { StoreWire.defaultNowMs() }
        self.sleep = sleep ?? { try await StoreWire.defaultSleep(milliseconds: $0) }
        self.transport = transport
    }

    public init(
        baseURL: String,
        auth: StoreAuth = .none,
        principal: String? = nil,
        protocolVersion: UInt32 = StoreHttpProtocol.protocolVersion,
        maxCacheEntries: Int = StoreHttpProtocol.defaultMaxCacheEntries,
        retryMs: UInt64 = StoreHttpProtocol.defaultRetryMs,
        maxRetryMs: UInt64 = StoreHttpProtocol.defaultMaxRetryMs,
        minHealthyStreamMs: UInt64 = StoreHttpProtocol.defaultMinHealthyStreamMs,
        requestTimeoutSeconds: TimeInterval = StoreHttpProtocol.defaultRequestTimeoutSeconds,
        sseIdleTimeoutSeconds: TimeInterval = StoreHttpProtocol.defaultSSEIdleTimeoutSeconds,
        maxSSEFrameBytes: Int = StoreHttpProtocol.defaultMaxSSEFrameBytes,
        random: @escaping @Sendable () -> Double = { Double.random(in: 0..<1) },
        nowMs: (@Sendable () -> UInt64)? = nil,
        sleep: (@Sendable (UInt64) async throws -> Void)? = nil,
        transport: (any StoreHttpTransport)? = nil
    ) throws {
        let parsed = try NormalizedServerURL.parse(baseURL, requireExplicitScheme: true)
        self.init(
            serverURL: parsed,
            auth: auth,
            principal: principal,
            protocolVersion: protocolVersion,
            maxCacheEntries: maxCacheEntries,
            retryMs: retryMs,
            maxRetryMs: maxRetryMs,
            minHealthyStreamMs: minHealthyStreamMs,
            requestTimeoutSeconds: requestTimeoutSeconds,
            sseIdleTimeoutSeconds: sseIdleTimeoutSeconds,
            maxSSEFrameBytes: maxSSEFrameBytes,
            random: random,
            nowMs: nowMs,
            sleep: sleep,
            transport: transport
        )
    }

    public var debugDescription: String {
        "StoreHttpClientOptions(baseURL: \(serverURL.baseURLString), auth: \(auth), principal: \(principal ?? "nil"), protocolVersion: \(protocolVersion), maxCacheEntries: \(maxCacheEntries))"
    }
}

// MARK: - StoreHttpClient

/// Direct, zero-external-dependency HTTP/SSE client for a single `imp store --http` endpoint,
/// skipping `imp ui` and speaking the exact `plugins/store_http` protocol as a peer actor.
public final class StoreHttpClient: @unchecked Sendable, CustomDebugStringConvertible {
    private enum AuthState: Equatable {
        case none
        case bearer(String)
        case cleared

        var token: String? {
            if case let .bearer(value) = self { return value }
            return nil
        }
    }

    private struct RequestSnapshot {
        let authState: AuthState
        let principal: String?
        let authGeneration: UInt64
        let cacheEpoch: UInt64
    }

    public let serverURL: NormalizedServerURL
    public var baseURL: String { serverURL.baseURLString }
    public let protocolVersion: UInt32
    public let maxCacheEntries: Int

    private let retryMs: UInt64
    private let maxRetryMs: UInt64
    private let minHealthyStreamMs: UInt64
    private let requestTimeoutSeconds: TimeInterval
    private let sseIdleTimeoutSeconds: TimeInterval
    private let maxSSEFrameBytes: Int
    private let random: @Sendable () -> Double
    private let nowMs: @Sendable () -> UInt64
    private let sleep: @Sendable (UInt64) async throws -> Void
    private let transport: any StoreHttpTransport

    private let lock = NSLock()
    private var authState: AuthState
    private var principalValue: String?
    private var authGeneration: UInt64 = 0
    private var cacheEpoch: UInt64 = 0
    private let cache: StoreETagCache
    private var nextOpId: UInt64 = 0
    private var activeCancellers: [UInt64: @Sendable () -> Void] = [:]

    public init(options: StoreHttpClientOptions) throws {
        guard options.protocolVersion >= 1 else {
            throw StoreClientError.invalidProtocolVersion(options.protocolVersion)
        }
        guard options.requestTimeoutSeconds.isFinite, options.requestTimeoutSeconds > 0 else {
            throw StoreClientError.invalidTimeout("requestTimeoutSeconds")
        }
        guard options.sseIdleTimeoutSeconds.isFinite, options.sseIdleTimeoutSeconds > 0 else {
            throw StoreClientError.invalidTimeout("sseIdleTimeoutSeconds")
        }
        guard options.maxSSEFrameBytes > 0 else {
            throw StoreClientError.invalidMaxSSEFrameBytes(options.maxSSEFrameBytes)
        }
        let initialAuth = try Self.parseAuth(options.auth)
        let initialPrincipal = try StoreWire.validatePrincipal(options.principal)

        self.serverURL = options.serverURL
        self.protocolVersion = options.protocolVersion
        self.maxCacheEntries = max(0, options.maxCacheEntries)
        self.retryMs = options.retryMs
        self.maxRetryMs = max(options.retryMs, options.maxRetryMs)
        self.minHealthyStreamMs = options.minHealthyStreamMs
        self.requestTimeoutSeconds = options.requestTimeoutSeconds
        self.sseIdleTimeoutSeconds = options.sseIdleTimeoutSeconds
        self.maxSSEFrameBytes = options.maxSSEFrameBytes
        self.random = options.random
        self.nowMs = options.nowMs
        self.sleep = options.sleep
        self.transport = options.transport ?? URLSessionStoreTransport()
        self.authState = initialAuth
        self.principalValue = initialPrincipal
        self.cache = StoreETagCache(capacity: self.maxCacheEntries)
    }

    public var debugDescription: String {
        "StoreHttpClient(baseURL: \(baseURL), protocolVersion: \(protocolVersion), hasToken: \(hasToken), isCleared: \(isCleared), cacheSize: \(cacheSize))"
    }

    /// Whether this client currently holds a non-empty Bearer token (never exposes the token).
    public var hasToken: Bool {
        lock.withLock { authState.token != nil }
    }

    /// Whether `clear()` was called without a subsequent `setAuth(_:)`.
    public var isCleared: Bool {
        lock.withLock { authState == .cleared }
    }

    /// Current bound `x-impromptu-principal`, if any.
    public var principal: String? {
        lock.withLock { principalValue }
    }

    /// Number of entries currently held in this client's bounded weak-ETag LRU cache.
    public var cacheSize: Int {
        lock.withLock { cache.count }
    }

    /// Replaces credentials, wipes the weak-ETag cache, cancels open requests/streams,
    /// and resets the underlying transport session.
    public func setAuth(_ auth: StoreAuth) throws {
        let next = try Self.parseAuth(auth)
        let cancellers = lock.withLock { () -> [@Sendable () -> Void] in
            authState = next
            return resetLocked()
        }
        for cancel in cancellers { cancel() }
        transport.invalidate()
    }

    /// Updates the viewer-scoped `x-impromptu-principal`, wiping the weak-ETag cache
    /// and cancelling in-flight requests/streams.
    public func setPrincipal(_ newPrincipal: String?) throws {
        let validated = try StoreWire.validatePrincipal(newPrincipal)
        let cancellers = lock.withLock { () -> [@Sendable () -> Void] in
            principalValue = validated
            return resetLocked()
        }
        for cancel in cancellers { cancel() }
        transport.invalidate()
    }

    /// Drops all cached weak-ETag entries and invalidates in-flight cache writes.
    public func clearCache() {
        lock.withLock {
            cacheEpoch &+= 1
            cache.removeAll()
        }
    }

    /// Wipes credentials and cached ETags immediately, cancels all open requests and SSE
    /// streams, invalidates the transport session, and fails future authenticated calls closed.
    public func clear() {
        let cancellers = lock.withLock { () -> [@Sendable () -> Void] in
            authState = .cleared
            return resetLocked()
        }
        for cancel in cancellers { cancel() }
        transport.invalidate()
    }

    // MARK: - Public Endpoints

    /// Performs strictly unauthenticated `GET /api/hello` v2 discovery (no `Authorization`,
    /// no `x-impromptu-principal`, `httpShouldHandleCookies = false`) and validates protocol
    /// compatibility before decoding v2-specific fields so v1/v3 servers surface `426`.
    public func hello() async throws -> HelloResponse {
        let snap = snapshot()
        return try await runTracked(authGeneration: snap.authGeneration, requireAuthed: false) {
            let (body, _, _) = try await self.performUnary(
                path: "/hello",
                authenticated: false,
                method: "GET",
                body: nil,
                extraHeaders: [:],
                snapshot: snap
            )
            let probe = try StoreWire.decode(HelloVersionProbe.self, from: body)
            guard probe.service == StoreHttpProtocol.serviceName else {
                throw StoreHttpError(
                    status: 502,
                    code: .internalError,
                    message: "Unexpected discovery service."
                )
            }
            let pv = Self.strictUInt32(probe.protocolVersion)
            let mv = Self.strictUInt32(probe.minProtocolVersion)
            guard let serverVersion = pv,
                  let minVersion = mv,
                  minVersion >= 1,
                  minVersion <= serverVersion,
                  self.protocolVersion >= minVersion,
                  self.protocolVersion <= serverVersion else {
                throw StoreHttpError(
                    status: 426,
                    code: .upgradeRequired,
                    message: "Incompatible Store protocol version.",
                    serverVersion: pv,
                    minVersion: mv
                )
            }
            return try StoreWire.decode(HelloResponse.self, from: body)
        }
    }

    /// Executes `POST /api/v1/commit` with automatic lowercase UUIDv4 `client_op_id` generation
    /// and idempotent retry on transient network drops only (never retries HTTP `3xx`/`4xx`/`5xx`,
    /// TLS errors, decode errors, or cancellation).
    public func commit(
        _ request: CommitRequest,
        maxRetries: Int = StoreHttpProtocol.defaultCommitMaxRetries
    ) async throws -> CommitResponse {
        var wireRequest = request
        let clientOpId = request.clientOpId ?? UUID().uuidString.lowercased()
        wireRequest.clientOpId = clientOpId
        let body = try StoreWire.encode(wireRequest)
        let retryLimit = max(0, maxRetries)

        let snap = try requireAuthedSnapshot()
        return try await runTracked(authGeneration: snap.authGeneration, requireAuthed: true) {
            var attempt = 0
            while true {
                try Task.checkCancellation()
                try self.ensureGeneration(snap.authGeneration, requireAuthed: true)
                let responseBody: Data
                let headers: [String: String]
                do {
                    let result = try await self.performUnary(
                        path: "/commit",
                        authenticated: true,
                        method: "POST",
                        body: body,
                        extraHeaders: [:],
                        snapshot: snap
                    )
                    responseBody = result.0
                    headers = result.2
                } catch let transportError as HTTPTransportError {
                    guard Self.isRetryableNetworkDrop(transportError),
                          !Task.isCancelled,
                          self.isGenerationCurrent(snap.authGeneration),
                          attempt < retryLimit else {
                        throw transportError
                    }
                    let delay = self.backoffDelayMs(attempt: attempt)
                    attempt += 1
                    try await self.sleep(delay)
                    continue
                }
                let decoded = try StoreWire.decode(CommitResult.self, from: responseBody)
                return CommitResponse(data: decoded, clientOpId: clientOpId, headers: headers)
            }
        }
    }

    /// Executes `POST /api/v1/read` (`read` or `try_read_table`) with viewer-scoped weak-ETag caching.
    public func read<T: Decodable & Sendable>(
        _ request: ReadRequest,
        as type: T.Type = JSONValue.self
    ) async throws -> CachedResponse<ReadEnvelope<T>> {
        let body = try StoreWire.encode(request)
        return try await performCached(subpath: "/read", method: "POST", body: body, as: ReadEnvelope<T>.self)
    }

    /// Executes `POST /api/v1/read` (`op: "table_revs"`) with viewer-scoped weak-ETag caching.
    public func read(_ request: ReadTableRevsRequest) async throws -> CachedResponse<TableRevsResponse> {
        let body = try StoreWire.encode(request)
        return try await performCached(subpath: "/read", method: "POST", body: body, as: TableRevsResponse.self)
    }

    /// Executes `POST /api/v1/query` with viewer-scoped weak-ETag caching.
    public func query<T: Decodable & Sendable>(
        _ request: QueryRequest,
        as type: T.Type = JSONValue.self
    ) async throws -> CachedResponse<ReadEnvelope<T>> {
        let body = try StoreWire.encode(request)
        return try await performCached(subpath: "/query", method: "POST", body: body, as: ReadEnvelope<T>.self)
    }

    /// Executes `POST /api/v1/table_revs` with viewer-scoped weak-ETag caching, preserving `{}` vs `null`.
    public func tableRevs(_ tables: [String]) async throws -> CachedResponse<TableRevsResponse> {
        let body = try StoreWire.encode(TableRevsRequest(tables: tables))
        return try await performCached(subpath: "/table_revs", method: "POST", body: body, as: TableRevsResponse.self)
    }

    /// Uploads a content-addressed blob via `PUT /api/v1/blobs/{sha256}` (when `sha256` is given)
    /// or `POST /api/v1/blobs`.
    public func putBlob(
        _ data: Data,
        sha256: String? = nil,
        contentType: String = "application/octet-stream"
    ) async throws -> BlobMeta {
        let cleanContentType = try StoreWire.validateVisibleASCIIHeader(contentType, name: "content-type")
        let path: String
        let method: String
        if let sha256 {
            let digest = try StoreWire.validateSHA256Hex(sha256)
            path = "/blobs/\(digest)"
            method = "PUT"
        } else {
            path = "/blobs"
            method = "POST"
        }
        let snap = try requireAuthedSnapshot()
        return try await runTracked(authGeneration: snap.authGeneration, requireAuthed: true) {
            let (body, _, _) = try await self.performUnary(
                path: path,
                authenticated: true,
                method: method,
                body: data,
                extraHeaders: ["content-type": cleanContentType],
                snapshot: snap
            )
            return try StoreWire.decode(BlobMeta.self, from: body)
        }
    }

    /// Downloads an ACL-checked blob via `GET /api/v1/blobs/{sha256}`.
    public func getBlob(_ sha256: String) async throws -> BlobResponse {
        let digest = try StoreWire.validateSHA256Hex(sha256)
        let snap = try requireAuthedSnapshot()
        return try await runTracked(authGeneration: snap.authGeneration, requireAuthed: true) {
            let (body, _, headers) = try await self.performUnary(
                path: "/blobs/\(digest)",
                authenticated: true,
                method: "GET",
                body: nil,
                extraHeaders: ["accept": "*/*"],
                snapshot: snap
            )
            return BlobResponse(
                data: body,
                contentType: headers["content-type"] ?? "application/octet-stream",
                etag: headers["etag"],
                headers: headers
            )
        }
    }

    /// Opens a `GET /api/v1/events` SSE subscription with `Last-Event-ID` resume, bounded
    /// jittered backoff, `hello`-then-EOF spin protection, fatal stop on `401`/`403`/`426`
    /// (plus `204`, `3xx`, other non-`408`/`429` `4xx`, and TLS errors), and `Task` cancellation.
    public func openEventStream(_ options: EventStreamOptions = EventStreamOptions()) -> StoreEventStream {
        let initialLastId = options.lastEventId ?? ""
        if !initialLastId.isEmpty,
           (try? StoreWire.validateVisibleASCIIHeader(initialLastId, name: StoreHttpProtocol.lastEventIdHeader)) == nil {
            let err = StoreHttpError(
                status: 400,
                code: .validation,
                message: "Invalid Last-Event-ID header value."
            )
            return Self.makeFailedStream(initialLastEventId: "", error: err, onError: options.onError)
        }

        let stream = StoreEventStream(initialLastEventId: initialLastId)
        let registration = lock.withLock { () -> (UInt64, RequestSnapshot)? in
            guard authState != .cleared else { return nil }
            let snap = snapshotLocked()
            nextOpId &+= 1
            let opId = nextOpId
            activeCancellers[opId] = { stream.close() }
            return (opId, snap)
        }

        guard let (opId, snap) = registration else {
            let err = Self.clearedError()
            return Self.makeFailedStream(initialLastEventId: initialLastId, error: err, onError: options.onError)
        }

        let task = Task<StoreHttpError?, Never> { [weak self] in
            guard let self else {
                stream.markClosed()
                return nil
            }
            defer {
                stream.markClosed()
                self.unregisterOp(opId)
            }
            return await self.runEventStreamLoop(stream: stream, options: options, snapshot: snap)
        }
        stream.attach(task)
        return stream
    }

    // MARK: - Internal Helpers

    private static func makeFailedStream(
        initialLastEventId: String,
        error: StoreHttpError,
        onError: (@Sendable (any Error, Bool) -> Void)?
    ) -> StoreEventStream {
        let stream = StoreEventStream(initialLastEventId: initialLastEventId, closed: true)
        let task = Task<StoreHttpError?, Never> {
            onError?(error, true)
            return error
        }
        stream.attach(task)
        return stream
    }

    private func runEventStreamLoop(
        stream: StoreEventStream,
        options: EventStreamOptions,
        snapshot snap: RequestSnapshot
    ) async -> StoreHttpError? {
        var attempt = 0
        while !Task.isCancelled && !stream.isClosed && isGenerationCurrent(snap.authGeneration) {
            var sawHello = false
            var sawDataOrHeartbeat = false
            var helloAtMs: UInt64 = 0

            do {
                let lastId = stream.lastEventId
                let queryString = try StoreWire.buildEventStreamQuery(
                    options.query,
                    hasLastEventId: !lastId.isEmpty
                )
                var extra: [String: String] = ["accept": "text/event-stream"]
                if !lastId.isEmpty {
                    extra[StoreHttpProtocol.lastEventIdHeader] = lastId
                }
                let urlRequest = try buildURLRequest(
                    path: "/events\(queryString)",
                    authenticated: true,
                    method: "GET",
                    body: nil,
                    extraHeaders: extra,
                    timeout: sseIdleTimeoutSeconds,
                    snapshot: snap
                )
                let http: HTTPURLResponse
                let chunks: AsyncThrowingStream<Data, any Error>
                do {
                    (http, chunks) = try await transport.stream(for: urlRequest)
                } catch {
                    throw HTTPTransportError.classify(error)
                }
                if Task.isCancelled || stream.isClosed || !isGenerationCurrent(snap.authGeneration) {
                    break
                }
                let headers = StoreWire.lowercaseHeaders(http)
                let status = http.statusCode
                if !(200..<300).contains(status) || status == 204 {
                    let isRedirect = (300..<400).contains(status) && status != 304
                    let errorBody: Data? = isRedirect
                        ? nil
                        : await Self.readBoundedErrorBody(
                            from: chunks,
                            limit: StoreHttpProtocol.maxSSEErrorBodyBytes
                        )
                    throw Self.makeHttpError(
                        status: status,
                        headers: headers,
                        body: errorBody,
                        isRedirect: isRedirect,
                        token: snap.authState.token
                    )
                }

                options.onOpen?()
                var parser = SSEFrameParser(maxFrameBytes: maxSSEFrameBytes)

                for try await chunk in chunks {
                    if Task.isCancelled || stream.isClosed || !isGenerationCurrent(snap.authGeneration) {
                        break
                    }
                    let frames = try parser.feed(chunk)
                    for frame in frames {
                        if Task.isCancelled || stream.isClosed || !isGenerationCurrent(snap.authGeneration) {
                            break
                        }
                        // Check event name before JSON decoding so unknown future frames are skipped safely.
                        switch frame.event {
                        case "hello":
                            let payload = try StoreWire.decode(SseHelloPayload.self, from: Data(frame.data.utf8))
                            if let id = frame.id {
                                stream.setLastEventId(id)
                            }
                            if !sawHello {
                                sawHello = true
                                helloAtMs = nowMs()
                            }
                            options.onHello?(payload)
                        case "store_event":
                            let event = try StoreWire.decode(StoreEvent.self, from: Data(frame.data.utf8))
                            if let id = frame.id {
                                stream.setLastEventId(id)
                            }
                            sawDataOrHeartbeat = true
                            attempt = 0
                            options.onEvent?(event, stream.lastEventId)
                        case "resync":
                            let payload = try StoreWire.decode(SseResyncPayload.self, from: Data(frame.data.utf8))
                            if payload.reason.invalidatesETagCache {
                                clearCacheIfGeneration(snap.authGeneration)
                            }
                            if let id = frame.id {
                                stream.setLastEventId(id)
                            }
                            options.onResync?(payload.reason, payload)
                        case "heartbeat":
                            let payload = try StoreWire.decode(SseHeartbeatPayload.self, from: Data(frame.data.utf8))
                            if let id = frame.id {
                                stream.setLastEventId(id)
                            }
                            sawDataOrHeartbeat = true
                            attempt = 0
                            options.onHeartbeat?(payload)
                        default:
                            break
                        }
                    }
                    if Task.isCancelled || stream.isClosed || !isGenerationCurrent(snap.authGeneration) {
                        break
                    }
                }
            } catch {
                if Task.isCancelled || stream.isClosed || !isGenerationCurrent(snap.authGeneration) {
                    break
                }
                if error is CancellationError {
                    break
                }
                if let transportError = error as? HTTPTransportError, transportError == .cancelled {
                    break
                }
                if let httpError = error as? StoreHttpError {
                    let fatal = Self.isFatalSSEStatus(httpError.status)
                    if fatal {
                        stream.markClosed()
                    }
                    options.onError?(httpError, fatal)
                    if fatal {
                        return httpError
                    }
                } else if let transportError = error as? HTTPTransportError, transportError.isTLSFailure {
                    stream.markClosed()
                    options.onError?(transportError, true)
                    return nil
                } else {
                    options.onError?(error, false)
                }
            }

            if Task.isCancelled || stream.isClosed || !isGenerationCurrent(snap.authGeneration) {
                break
            }

            // Guard against `hello`-then-immediate-EOF spin: only reset backoff after a real
            // `store_event`/`heartbeat` or once a post-`hello` stream survived `minHealthyStreamMs`.
            if !sawDataOrHeartbeat && sawHello {
                let endedAtMs = nowMs()
                let elapsed = endedAtMs >= helloAtMs ? endedAtMs - helloAtMs : 0
                if elapsed >= minHealthyStreamMs {
                    attempt = 0
                }
            }

            let delay = backoffDelayMs(attempt: attempt)
            attempt = min(attempt + 1, 30)
            do {
                try await sleep(delay)
            } catch {
                break
            }
        }
        return nil
    }

    private static func readBoundedErrorBody(
        from chunks: AsyncThrowingStream<Data, any Error>,
        limit: Int
    ) async -> Data? {
        var collected = Data()
        do {
            for try await chunk in chunks {
                let remaining = limit - collected.count
                if remaining <= 0 { break }
                if chunk.count >= remaining {
                    collected.append(chunk.prefix(remaining))
                    break
                }
                collected.append(chunk)
            }
        } catch {
            return collected.isEmpty ? nil : collected
        }
        return collected.isEmpty ? nil : collected
    }

    private func performCached<T: Decodable & Sendable>(
        subpath: String,
        method: String,
        body: Data?,
        as type: T.Type
    ) async throws -> CachedResponse<T> {
        let bodyKey = body.map { String(decoding: $0, as: UTF8.self) } ?? ""
        let initialSnap = try requireAuthedSnapshot()

        return try await runTracked(authGeneration: initialSnap.authGeneration, requireAuthed: true) {
            var allowConditional = true
            while true {
                let (snap, cacheKey, hit) = try self.lookupCache(
                    expectedGeneration: initialSnap.authGeneration,
                    method: method,
                    subpath: subpath,
                    bodyKey: bodyKey,
                    allowConditional: allowConditional
                )
                var extra: [String: String] = [:]
                if let hit {
                    extra[StoreHttpProtocol.ifNoneMatchHeader] = hit.etag
                }

                let responseBody: Data
                let status: Int
                let headers: [String: String]
                do {
                    let result = try await self.performUnary(
                        path: subpath,
                        authenticated: true,
                        method: method,
                        body: body,
                        extraHeaders: extra,
                        snapshot: snap
                    )
                    responseBody = result.0
                    status = result.1
                    headers = result.2
                } catch let httpError as StoreHttpError {
                    if httpError.status == 401 || httpError.status == 403 {
                        self.removeCacheEntry(cacheKey)
                    }
                    throw httpError
                }

                let fromCache = status == 304
                let rawETag = headers["etag"] ?? (fromCache ? hit?.etag : nil)

                if fromCache {
                    guard let hit else {
                        throw StoreHttpError(
                            status: 304,
                            code: .internalError,
                            message: "Unexpected 304 Not Modified without cached entry."
                        )
                    }
                    if let responseETag = headers["etag"],
                       !StoreWire.weakETagsMatch(responseETag, hit.etag) {
                        self.removeCacheEntry(cacheKey)
                        throw StoreHttpError(
                            status: 304,
                            code: .internalError,
                            message: "304 Not Modified ETag did not match cached entry."
                        )
                    }
                    // If `clearCache()` ran mid-flight (e.g. `acl_changed`), revalidate once uncached
                    // rather than serving a pre-invalidation cached payload.
                    if allowConditional && !self.isCacheEpochCurrent(snap.cacheEpoch) {
                        allowConditional = false
                        continue
                    }
                    let decoded = try StoreWire.decode(T.self, from: hit.body)
                    self.updateCache(
                        key: cacheKey,
                        expectedGeneration: snap.authGeneration,
                        expectedEpoch: snap.cacheEpoch,
                        etag: rawETag,
                        cacheControl: headers["cache-control"],
                        body: hit.body
                    )
                    return CachedResponse(data: decoded, fromCache: true, etag: rawETag, headers: headers)
                }

                let decoded = try StoreWire.decode(T.self, from: responseBody)
                self.updateCache(
                    key: cacheKey,
                    expectedGeneration: snap.authGeneration,
                    expectedEpoch: snap.cacheEpoch,
                    etag: rawETag,
                    cacheControl: headers["cache-control"],
                    body: responseBody
                )
                return CachedResponse(data: decoded, fromCache: false, etag: rawETag, headers: headers)
            }
        }
    }

    private func performUnary(
        path: String,
        authenticated: Bool,
        method: String,
        body: Data?,
        extraHeaders: [String: String],
        snapshot snap: RequestSnapshot
    ) async throws -> (Data, Int, [String: String]) {
        try Task.checkCancellation()
        try ensureGeneration(snap.authGeneration, requireAuthed: authenticated)
        let request = try buildURLRequest(
            path: path,
            authenticated: authenticated,
            method: method,
            body: body,
            extraHeaders: extraHeaders,
            timeout: requestTimeoutSeconds,
            snapshot: snap
        )
        let data: Data
        let http: HTTPURLResponse
        do {
            (data, http) = try await transport.data(for: request)
        } catch {
            throw HTTPTransportError.classify(error)
        }
        try ensureGeneration(snap.authGeneration, requireAuthed: authenticated)
        let headers = StoreWire.lowercaseHeaders(http)
        let status = http.statusCode
        let sentIfNoneMatch = extraHeaders[StoreHttpProtocol.ifNoneMatchHeader] != nil
        if ((200..<300).contains(status) && status != 204) || (status == 304 && sentIfNoneMatch) {
            return (data, status, headers)
        }
        let isRedirect = (300..<400).contains(status) && status != 304
        throw Self.makeHttpError(
            status: status,
            headers: headers,
            body: isRedirect ? nil : data,
            isRedirect: isRedirect,
            token: snap.authState.token
        )
    }

    private func buildURLRequest(
        path: String,
        authenticated: Bool,
        method: String,
        body: Data?,
        extraHeaders: [String: String],
        timeout: TimeInterval,
        snapshot snap: RequestSnapshot
    ) throws -> URLRequest {
        if authenticated && snap.authState == .cleared {
            throw Self.clearedError()
        }
        let prefix = authenticated ? StoreHttpProtocol.apiPrefix : "/api"
        let fullURLString = serverURL.baseURLString + prefix + path
        guard let url = URL(string: fullURLString) else {
            throw StoreClientError.invalidURL(fullURLString)
        }
        var request = URLRequest(
            url: url,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: timeout
        )
        request.httpMethod = method
        // Never attach or accept shared cookies on `/api/hello` or Bearer-authenticated calls.
        request.httpShouldHandleCookies = false
        request.httpBody = body
        request.setValue("application/json", forHTTPHeaderField: "accept")
        request.setValue(String(protocolVersion), forHTTPHeaderField: StoreHttpProtocol.protocolVersionHeader)
        if body != nil {
            request.setValue("application/json", forHTTPHeaderField: "content-type")
        }
        for (name, value) in extraHeaders {
            request.setValue(value, forHTTPHeaderField: name)
        }
        if authenticated {
            if let token = snap.authState.token {
                request.setValue("Bearer \(token)", forHTTPHeaderField: "authorization")
            }
            if let principal = snap.principal {
                request.setValue(principal, forHTTPHeaderField: StoreHttpProtocol.principalHeader)
            }
        }
        return request
    }

    private func runTracked<T: Sendable>(
        authGeneration expectedGen: UInt64,
        requireAuthed: Bool,
        operation: @escaping @Sendable () async throws -> T
    ) async throws -> T {
        try Task.checkCancellation()
        let task = Task<T, any Error> {
            try await operation()
        }
        let registration = lock.withLock { () -> Result<UInt64, any Error> in
            if authGeneration != expectedGen {
                if requireAuthed && authState == .cleared {
                    return .failure(Self.clearedError())
                }
                return .failure(CancellationError())
            }
            if requireAuthed && authState == .cleared {
                return .failure(Self.clearedError())
            }
            nextOpId &+= 1
            let opId = nextOpId
            activeCancellers[opId] = { task.cancel() }
            return .success(opId)
        }
        let opId: UInt64
        switch registration {
        case let .success(id):
            opId = id
        case let .failure(err):
            task.cancel()
            throw err
        }
        defer { unregisterOp(opId) }
        do {
            return try await withTaskCancellationHandler {
                try await task.value
            } onCancel: {
                task.cancel()
            }
        } catch {
            if requireAuthed && !isGenerationCurrent(expectedGen) && isCleared {
                throw Self.clearedError()
            }
            throw error
        }
    }

    private func unregisterOp(_ opId: UInt64) {
        lock.withLock {
            _ = activeCancellers.removeValue(forKey: opId)
        }
    }

    private func resetLocked() -> [@Sendable () -> Void] {
        authGeneration &+= 1
        cacheEpoch &+= 1
        cache.removeAll()
        let cancellers = Array(activeCancellers.values)
        activeCancellers.removeAll(keepingCapacity: false)
        return cancellers
    }

    private func snapshotLocked() -> RequestSnapshot {
        RequestSnapshot(
            authState: authState,
            principal: principalValue,
            authGeneration: authGeneration,
            cacheEpoch: cacheEpoch
        )
    }

    private func snapshot() -> RequestSnapshot {
        lock.withLock { snapshotLocked() }
    }

    private func requireAuthedSnapshot() throws -> RequestSnapshot {
        let snap = snapshot()
        if snap.authState == .cleared {
            throw Self.clearedError()
        }
        return snap
    }

    private func isGenerationCurrent(_ expected: UInt64) -> Bool {
        lock.withLock { authGeneration == expected }
    }

    private func isCacheEpochCurrent(_ expected: UInt64) -> Bool {
        lock.withLock { cacheEpoch == expected }
    }

    private func ensureGeneration(_ expected: UInt64, requireAuthed: Bool) throws {
        let error = lock.withLock { () -> (any Error)? in
            if requireAuthed && authState == .cleared {
                return Self.clearedError()
            }
            if authGeneration != expected {
                return CancellationError()
            }
            return nil
        }
        if let error { throw error }
    }

    private func clearCacheIfGeneration(_ expected: UInt64) {
        lock.withLock {
            guard authGeneration == expected else { return }
            cacheEpoch &+= 1
            cache.removeAll()
        }
    }

    private func lookupCache(
        expectedGeneration: UInt64,
        method: String,
        subpath: String,
        bodyKey: String,
        allowConditional: Bool
    ) throws -> (RequestSnapshot, String, StoreETagCache.Entry?) {
        try lock.withLock {
            if authState == .cleared {
                throw Self.clearedError()
            }
            if authGeneration != expectedGeneration {
                throw CancellationError()
            }
            let snap = snapshotLocked()
            let viewer = snap.principal ?? ""
            let key = "\(snap.cacheEpoch)\0\(viewer)\0\(method)\0\(subpath)\0\(bodyKey)"
            let hit = allowConditional ? cache.peek(key) : nil
            return (snap, key, hit)
        }
    }

    private func removeCacheEntry(_ key: String) {
        lock.withLock { cache.remove(key) }
    }

    private func updateCache(
        key: String,
        expectedGeneration: UInt64,
        expectedEpoch: UInt64,
        etag: String?,
        cacheControl: String?,
        body: Data
    ) {
        lock.withLock {
            guard authGeneration == expectedGeneration, cacheEpoch == expectedEpoch else {
                return
            }
            guard maxCacheEntries > 0,
                  let etag,
                  StoreWire.stripETagQuotes(etag) != nil,
                  !StoreWire.hasNoStoreDirective(cacheControl) else {
                cache.remove(key)
                return
            }
            cache.put(key, entry: StoreETagCache.Entry(etag: etag, body: body))
        }
    }

    private func backoffDelayMs(attempt: Int) -> UInt64 {
        let shift = min(max(0, attempt), 20)
        let (scaled, overflow) = retryMs.multipliedReportingOverflow(by: UInt64(1) << shift)
        let bounded = overflow ? maxRetryMs : min(maxRetryMs, scaled)
        let rawJitter = random()
        let jitter = rawJitter.isFinite ? min(1.0, max(0.0, rawJitter)) : 0.5
        let delay = (Double(bounded) * (0.5 + 0.5 * jitter)).rounded(.towardZero)
        if delay >= Double(maxRetryMs) {
            return maxRetryMs
        }
        return UInt64(max(0.0, delay))
    }

    private static func parseAuth(_ auth: StoreAuth) throws -> AuthState {
        switch auth {
        case .none:
            return .none
        case let .bearer(raw):
            return .bearer(try StoreWire.validateBearerToken(raw))
        }
    }

    private static func clearedError() -> StoreHttpError {
        StoreHttpError(
            status: 401,
            code: .unauthorized,
            message: "Store client credentials were cleared."
        )
    }

    private static func strictUInt32(_ value: JSONValue?) -> UInt32? {
        guard case let .int(intValue) = value,
              intValue >= 0,
              intValue <= Int64(UInt32.max) else {
            return nil
        }
        return UInt32(intValue)
    }

    private static func isRetryableNetworkDrop(_ error: HTTPTransportError) -> Bool {
        switch error {
        case .timeout, .offline, .network:
            return true
        case .tlsFailed, .cancelled, .responseTooLarge:
            return false
        }
    }

    private static func isFatalSSEStatus(_ status: Int) -> Bool {
        status == 204 || ((300..<500).contains(status) && status != 408 && status != 429)
    }

    private static func makeHttpError(
        status: Int,
        headers: [String: String],
        body: Data?,
        isRedirect: Bool,
        token: String?
    ) -> StoreHttpError {
        let serverVersion = StoreWire.parseProtocolVersionHeader(headers)
        if isRedirect {
            return StoreHttpError(
                status: status,
                code: .permissionDenied,
                message: "HTTP redirect refused (\(status)).",
                serverVersion: serverVersion,
                isRedirect: true
            )
        }
        let envelope = body.flatMap { try? JSONDecoder().decode(ApiErrorEnvelope.self, from: $0) }
        let rawCode = envelope?.code.map { StoreWire.redact($0, token: token) }
        let message = envelope?.error.map { StoreWire.redact($0, token: token) }
        let funcName = envelope?.funcName.map { StoreWire.redact($0, token: token) }
        return StoreHttpError(
            status: status,
            rawCode: rawCode,
            message: message,
            funcName: funcName,
            serverVersion: serverVersion,
            isRedirect: false
        )
    }
}
