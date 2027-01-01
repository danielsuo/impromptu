import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

public enum HTTPMethod: String, Equatable, Sendable {
    case get = "GET"
    case post = "POST"
    case put = "PUT"
    case delete = "DELETE"
}

public struct HTTPRequest: Equatable, Sendable {
    public let url: URL
    public let method: HTTPMethod
    public let headers: [String: String]
    public let body: Data?
    public let timeoutSeconds: TimeInterval
    public let maxResponseBytes: Int?
    public let allowsConstrainedNetworkAccess: Bool

    public init(
        url: URL,
        method: HTTPMethod,
        headers: [String: String] = [:],
        body: Data? = nil,
        timeoutSeconds: TimeInterval,
        maxResponseBytes: Int? = nil,
        allowsConstrainedNetworkAccess: Bool = true
    ) {
        self.url = url
        self.method = method
        self.headers = headers
        self.body = body
        self.timeoutSeconds = timeoutSeconds
        self.maxResponseBytes = maxResponseBytes.map { max(0, $0) }
        self.allowsConstrainedNetworkAccess = allowsConstrainedNetworkAccess
    }
}

public struct HTTPResponse: Equatable, Sendable {
    public let statusCode: Int
    /// Lowercase-keyed response headers.
    public let headers: [String: String]
    public let body: Data

    public init(statusCode: Int, headers: [String: String] = [:], body: Data = Data()) {
        self.statusCode = statusCode
        var lowered: [String: String] = [:]
        lowered.reserveCapacity(headers.count)
        for (key, value) in headers {
            lowered[key.lowercased()] = value
        }
        self.headers = lowered
        self.body = body
    }

    public func header(_ name: String) -> String? {
        headers[name.lowercased()]
    }
}

public enum HTTPTransportError: Error, Equatable, Sendable, CustomStringConvertible {
    case tlsFailed(String)
    case timeout(String)
    case offline(String)
    case network(String)
    case responseTooLarge(Int)
    case cancelled

    public var isTLSFailure: Bool {
        if case .tlsFailed = self { return true }
        return false
    }

    public var description: String {
        switch self {
        case let .tlsFailed(msg), let .timeout(msg), let .offline(msg), let .network(msg):
            return msg
        case let .responseTooLarge(limit):
            return "HTTP response exceeded \(limit) bytes."
        case .cancelled:
            return "Request was cancelled."
        }
    }

    public static func classify(_ error: Error) -> HTTPTransportError {
        if let existing = error as? HTTPTransportError {
            return existing
        }
        if error is CancellationError {
            return .cancelled
        }
        let nsError = error as NSError
        if nsError.domain == NSURLErrorDomain {
            switch nsError.code {
            case NSURLErrorCancelled:
                return .cancelled
            case NSURLErrorTimedOut:
                return .timeout("Request timed out.")
            case NSURLErrorNotConnectedToInternet,
                 NSURLErrorNetworkConnectionLost,
                 NSURLErrorDataNotAllowed,
                 NSURLErrorInternationalRoamingOff,
                 NSURLErrorCallIsActive:
                return .offline("Network connection is unavailable.")
            case NSURLErrorSecureConnectionFailed,
                 NSURLErrorServerCertificateHasBadDate,
                 NSURLErrorServerCertificateUntrusted,
                 NSURLErrorServerCertificateHasUnknownRoot,
                 NSURLErrorServerCertificateNotYetValid,
                 NSURLErrorClientCertificateRejected,
                 NSURLErrorClientCertificateRequired,
                 NSURLErrorCannotLoadFromNetwork,
                 -1022: // NSURLErrorAppTransportSecurityRequiresSecureConnection
                if nsError.code == NSURLErrorCannotLoadFromNetwork {
                    return .offline("Network connection is unavailable.")
                }
                return .tlsFailed("TLS certificate or transport security verification failed.")
            case NSURLErrorCannotFindHost,
                 NSURLErrorCannotConnectToHost,
                 NSURLErrorDNSLookupFailed:
                return .network("Could not connect to the server.")
            default:
                return .network(nsError.localizedDescription)
            }
        }
        return .network(error.localizedDescription)
    }
}

/// Non-redirecting, cookieless HTTP transport used for native discovery and auth calls.
public protocol HTTPTransport: Sendable {
    func send(_ request: HTTPRequest) async throws -> HTTPResponse
}

/// Native `URLSession` adapter configured with an ephemeral, cookieless, cacheless session
/// that refuses automatic redirects so `302` SSO gates are surfaced and Bearer/proxy headers
/// are never forwarded across origins.
public final class URLSessionHTTPTransport: NSObject, HTTPTransport, URLSessionTaskDelegate, @unchecked Sendable {
    private let session: URLSession
    private let delegateProxy: NoRedirectDelegate

    public override init() {
        let config = URLSessionConfiguration.ephemeral
        config.httpShouldSetCookies = false
        config.httpCookieAcceptPolicy = .never
        config.httpCookieStorage = nil
        config.urlCache = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        #if canImport(Darwin)
        config.waitsForConnectivity = false
        #endif
        let delegate = NoRedirectDelegate()
        self.delegateProxy = delegate
        self.session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        super.init()
    }

    deinit {
        session.invalidateAndCancel()
    }

    public func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        var urlRequest = URLRequest(
            url: request.url,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: request.timeoutSeconds
        )
        urlRequest.httpMethod = request.method.rawValue
        urlRequest.httpShouldHandleCookies = false
        #if canImport(Darwin)
        urlRequest.allowsConstrainedNetworkAccess = request.allowsConstrainedNetworkAccess
        #endif
        urlRequest.httpBody = request.body
        for (name, value) in request.headers {
            urlRequest.setValue(value, forHTTPHeaderField: name)
        }

        if let maxBytes = request.maxResponseBytes {
            return try await sendBounded(urlRequest, maxBytes: maxBytes)
        }

        let box = TaskBox()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                let dataTask = session.dataTask(with: urlRequest) { data, response, error in
                    guard box.claimCompletion() else { return }
                    if let error {
                        continuation.resume(throwing: HTTPTransportError.classify(error))
                        return
                    }
                    guard let http = response as? HTTPURLResponse else {
                        continuation.resume(throwing: HTTPTransportError.network("Invalid HTTP response."))
                        return
                    }
                    continuation.resume(returning: Self.makeResponse(http: http, body: data ?? Data()))
                }
                if !box.store(dataTask) {
                    if box.claimCompletion() {
                        continuation.resume(throwing: HTTPTransportError.cancelled)
                    }
                    dataTask.cancel()
                    return
                }
                dataTask.resume()
            }
        } onCancel: {
            box.cancel()
        }
    }

    private func sendBounded(_ urlRequest: URLRequest, maxBytes: Int) async throws -> HTTPResponse {
        let box = TaskBox()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                let dataTask = session.dataTask(with: urlRequest)
                delegateProxy.register(taskId: dataTask.taskIdentifier, maxBytes: maxBytes) { result in
                    guard box.claimCompletion() else { return }
                    continuation.resume(with: result)
                }
                if !box.store(dataTask) {
                    delegateProxy.finish(taskId: dataTask.taskIdentifier, result: .failure(.cancelled))
                    dataTask.cancel()
                    return
                }
                dataTask.resume()
            }
        } onCancel: {
            box.cancel()
        }
    }

    private static func makeResponse(http: HTTPURLResponse, body: Data) -> HTTPResponse {
        var headers: [String: String] = [:]
        for (rawKey, rawVal) in http.allHeaderFields {
            if let key = rawKey as? String {
                headers[key.lowercased()] = String(describing: rawVal)
            }
        }
        return HTTPResponse(statusCode: http.statusCode, headers: headers, body: body)
    }

    private final class NoRedirectDelegate: NSObject, URLSessionDataDelegate, @unchecked Sendable {
        private struct BoundedEntry {
            let maxBytes: Int
            var response: HTTPURLResponse?
            var buffer = Data()
            let completion: (Result<HTTPResponse, HTTPTransportError>) -> Void
        }

        private let lock = NSLock()
        private var entries: [Int: BoundedEntry] = [:]

        func register(
            taskId: Int,
            maxBytes: Int,
            completion: @escaping (Result<HTTPResponse, HTTPTransportError>) -> Void
        ) {
            lock.lock()
            entries[taskId] = BoundedEntry(maxBytes: maxBytes, completion: completion)
            lock.unlock()
        }

        func finish(taskId: Int, result: Result<HTTPResponse, HTTPTransportError>) {
            lock.lock()
            let entry = entries.removeValue(forKey: taskId)
            lock.unlock()
            entry?.completion(result)
        }

        func urlSession(
            _ session: URLSession,
            task: URLSessionTask,
            willPerformHTTPRedirection response: HTTPURLResponse,
            newRequest request: URLRequest,
            completionHandler: @escaping (URLRequest?) -> Void
        ) {
            completionHandler(nil)
        }

        func urlSession(
            _ session: URLSession,
            dataTask: URLSessionDataTask,
            didReceive response: URLResponse,
            completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
        ) {
            guard let http = response as? HTTPURLResponse else {
                finish(taskId: dataTask.taskIdentifier, result: .failure(.network("Invalid HTTP response.")))
                completionHandler(.cancel)
                return
            }
            lock.lock()
            guard var entry = entries[dataTask.taskIdentifier] else {
                lock.unlock()
                completionHandler(.cancel)
                return
            }
            if http.expectedContentLength > Int64(entry.maxBytes) {
                entries.removeValue(forKey: dataTask.taskIdentifier)
                lock.unlock()
                entry.completion(.failure(.responseTooLarge(entry.maxBytes)))
                completionHandler(.cancel)
                return
            }
            entry.response = http
            entries[dataTask.taskIdentifier] = entry
            lock.unlock()
            completionHandler(.allow)
        }

        func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
            lock.lock()
            guard var entry = entries[dataTask.taskIdentifier] else {
                lock.unlock()
                return
            }
            if entry.buffer.count + data.count > entry.maxBytes {
                entries.removeValue(forKey: dataTask.taskIdentifier)
                lock.unlock()
                dataTask.cancel()
                entry.completion(.failure(.responseTooLarge(entry.maxBytes)))
                return
            }
            entry.buffer.append(data)
            entries[dataTask.taskIdentifier] = entry
            lock.unlock()
        }

        func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
            lock.lock()
            guard let entry = entries.removeValue(forKey: task.taskIdentifier) else {
                lock.unlock()
                return
            }
            lock.unlock()
            if let error {
                entry.completion(.failure(HTTPTransportError.classify(error)))
                return
            }
            guard let http = entry.response ?? (task.response as? HTTPURLResponse) else {
                entry.completion(.failure(.network("Invalid HTTP response.")))
                return
            }
            entry.completion(.success(URLSessionHTTPTransport.makeResponse(http: http, body: entry.buffer)))
        }
    }

    private final class TaskBox: @unchecked Sendable {
        private let lock = NSLock()
        private var task: URLSessionDataTask?
        private var cancelled = false
        private var completed = false

        func store(_ task: URLSessionDataTask) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            if cancelled { return false }
            self.task = task
            return true
        }

        func claimCompletion() -> Bool {
            lock.lock()
            defer { lock.unlock() }
            if completed { return false }
            completed = true
            return true
        }

        func cancel() {
            lock.lock()
            cancelled = true
            let current = task
            lock.unlock()
            current?.cancel()
        }
    }
}

public struct DiscoveryLimits: Equatable, Sendable {
    public let maxBlobBytes: Int64
    public let sseMaxGap: Int64

    public init(maxBlobBytes: Int64, sseMaxGap: Int64) {
        self.maxBlobBytes = maxBlobBytes
        self.sseMaxGap = sseMaxGap
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "max_blob_bytes": .int(maxBlobBytes),
            "sse_max_gap": .int(sseMaxGap),
        ])
    }
}

public struct DiscoveryPush: Equatable, Sendable {
    public let enabled: Bool
    public let modes: [String]
    public let webpushVapidPubkey: String?

    public init(enabled: Bool, modes: [String], webpushVapidPubkey: String?) {
        self.enabled = enabled
        self.modes = modes
        self.webpushVapidPubkey = webpushVapidPubkey
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "enabled": .bool(enabled),
            "modes": .array(modes.map(JSONValue.string)),
            "webpush_vapid_pubkey": webpushVapidPubkey.map(JSONValue.string) ?? .null,
        ])
    }
}

/// Unauthenticated discovery handshake from `GET /.well-known/impromptu` or `GET /api/hello` (§3.1).
public struct DiscoveryHandshake: Equatable, Sendable {
    public let role: String?
    public let instanceId: String
    public let displayName: String?
    public let protocolVersion: Int
    public let minProtocolVersion: Int
    public let serverVersion: String?
    public let storeApiPrefix: String?
    public let uiVersion: String
    public let assetManifestHash: String
    public let schemaVersion: Int64
    public let minClientSchema: Int64
    public let basePath: String
    public let authModes: [String]
    public let capabilities: [String]
    public let limits: DiscoveryLimits
    public let push: DiscoveryPush
    public let oidc: [String: JSONValue]?

    public var cached: CachedHandshake {
        CachedHandshake(
            protocolVersion: protocolVersion,
            minProtocolVersion: minProtocolVersion,
            uiVersion: uiVersion,
            authModes: authModes,
            capabilities: capabilities,
            role: role,
            storeApiPrefix: storeApiPrefix,
            serverVersion: serverVersion
        )
    }

    public var compatibility: ProtocolCompatibility {
        ProtocolCompatibility.evaluate(
            protocolVersion: protocolVersion,
            minProtocolVersion: minProtocolVersion
        )
    }

    /// Same-origin `StaticUiHost` proxied store mount (`/stores/<storeId>`), or `""` for direct/legacy hosts.
    public var storeMountPrefix: String {
        StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: storeApiPrefix)
    }

    /// True when the instance speaks Direct-Store `/api/v1/*` (standalone `store_http` or `StaticUiHost` proxy).
    public var isDirectStore: Bool {
        storeApiPrefix != nil || role == "store" || role == "ui"
    }

    public func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "service": .string(ImpromptuConstants.serviceName),
            "instance_id": .string(instanceId),
            "display_name": displayName.map(JSONValue.string) ?? .null,
            "protocol_version": .int(Int64(protocolVersion)),
            "min_protocol_version": .int(Int64(minProtocolVersion)),
            "ui_version": .string(uiVersion),
            "asset_manifest_hash": .string(assetManifestHash),
            "schema_version": .int(schemaVersion),
            "min_client_schema": .int(minClientSchema),
            "base_path": .string(basePath),
            "auth_modes": .array(authModes.map(JSONValue.string)),
            "capabilities": .array(capabilities.map(JSONValue.string)),
            "limits": limits.toJSONValue(),
            "push": push.toJSONValue(),
            "oidc": oidc.map(JSONValue.object) ?? .null,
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

    public static func parse(data: Data) -> Result<DiscoveryHandshake, DiscoveryParseError> {
        let json: JSONValue
        do {
            json = try JSONValue.parse(
                data: data,
                maxBytes: ImpromptuConstants.maxEnvelopeBytes,
                maxDepth: ImpromptuConstants.maxEnvelopeDepth,
                rejectTier1Keys: true
            )
        } catch {
            return .failure(DiscoveryParseError("Discovery response is not valid JSON."))
        }
        guard let obj = json.objectValue else {
            return .failure(DiscoveryParseError("Discovery response must be a JSON object."))
        }
        guard obj["service"]?.stringValue == ImpromptuConstants.serviceName else {
            return .failure(DiscoveryParseError("Discovery response is not an Impromptu server."))
        }
        guard let instanceId = obj["instance_id"]?.stringValue,
              Identifiers.isValidInstanceId(instanceId) else {
            return .failure(DiscoveryParseError("Discovery response has an invalid instance_id."))
        }
        let displayName: String?
        if let raw = obj["display_name"], !raw.isNull {
            guard let str = raw.stringValue else {
                return .failure(DiscoveryParseError("Discovery display_name must be a string or null."))
            }
            displayName = str
        } else {
            displayName = nil
        }
        guard let protoRaw = obj["protocol_version"]?.safeInt64Value,
              protoRaw >= 0, protoRaw <= Int64(Int32.max),
              let minProtoRaw = obj["min_protocol_version"]?.safeInt64Value,
              minProtoRaw >= 0, minProtoRaw <= Int64(Int32.max) else {
            return .failure(DiscoveryParseError("Discovery protocol version fields are invalid."))
        }
        guard let uiVersion = obj["ui_version"]?.stringValue,
              !uiVersion.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return .failure(DiscoveryParseError("Discovery ui_version is missing."))
        }
        guard let manifestHash = obj["asset_manifest_hash"]?.stringValue,
              !manifestHash.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return .failure(DiscoveryParseError("Discovery asset_manifest_hash is missing."))
        }
        guard let schemaVersion = obj["schema_version"]?.safeInt64Value, schemaVersion >= 0,
              let minClientSchema = obj["min_client_schema"]?.safeInt64Value, minClientSchema >= 0 else {
            return .failure(DiscoveryParseError("Discovery schema version fields are invalid."))
        }
        guard let rawBasePath = obj["base_path"]?.stringValue,
              let basePath = try? NormalizedServerURL.normalizeBasePath(rawBasePath) else {
            return .failure(DiscoveryParseError("Discovery base_path is invalid."))
        }
        guard let authModes = stringArray(obj["auth_modes"]),
              let capabilities = stringArray(obj["capabilities"]) else {
            return .failure(DiscoveryParseError("Discovery auth_modes/capabilities must be string arrays."))
        }
        guard let limitsObj = obj["limits"]?.objectValue,
              let maxBlobBytes = limitsObj["max_blob_bytes"]?.safeInt64Value, maxBlobBytes >= 0,
              let sseMaxGap = limitsObj["sse_max_gap"]?.safeInt64Value, sseMaxGap >= 0 else {
            return .failure(DiscoveryParseError("Discovery limits are invalid."))
        }
        guard let pushObj = obj["push"]?.objectValue,
              let pushEnabled = pushObj["enabled"]?.boolValue,
              let pushModes = stringArray(pushObj["modes"]) else {
            return .failure(DiscoveryParseError("Discovery push metadata is invalid."))
        }
        let vapid: String?
        if let raw = pushObj["webpush_vapid_pubkey"], !raw.isNull {
            guard let str = raw.stringValue else {
                return .failure(DiscoveryParseError("Discovery webpush_vapid_pubkey must be string or null."))
            }
            vapid = str
        } else {
            vapid = nil
        }
        let oidc: [String: JSONValue]?
        if let raw = obj["oidc"], !raw.isNull {
            guard let dict = raw.objectValue else {
                return .failure(DiscoveryParseError("Discovery oidc must be an object or null."))
            }
            oidc = dict
        } else {
            oidc = nil
        }
        let role: String?
        if let rawRole = obj["role"], !rawRole.isNull {
            guard let str = rawRole.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines), !str.isEmpty else {
                return .failure(DiscoveryParseError("Discovery role must be a non-empty string or null."))
            }
            role = str
        } else {
            role = nil
        }
        let storeApiPrefix: String?
        if let rawPrefix = obj["store_api_prefix"], !rawPrefix.isNull {
            guard let str = rawPrefix.stringValue,
                  str.hasPrefix("/"),
                  let norm = try? NormalizedServerURL.normalizeBasePath(str),
                  !norm.isEmpty else {
                return .failure(DiscoveryParseError("Discovery store_api_prefix is invalid."))
            }
            storeApiPrefix = norm
        } else {
            storeApiPrefix = nil
        }
        let serverVersion: String?
        if let rawServerVersion = obj["server_version"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
           !rawServerVersion.isEmpty {
            serverVersion = rawServerVersion
        } else {
            serverVersion = nil
        }
        return .success(DiscoveryHandshake(
            role: role,
            instanceId: instanceId,
            displayName: displayName,
            protocolVersion: Int(protoRaw),
            minProtocolVersion: Int(minProtoRaw),
            serverVersion: serverVersion,
            storeApiPrefix: storeApiPrefix,
            uiVersion: uiVersion,
            assetManifestHash: manifestHash,
            schemaVersion: schemaVersion,
            minClientSchema: minClientSchema,
            basePath: basePath,
            authModes: authModes,
            capabilities: capabilities,
            limits: DiscoveryLimits(maxBlobBytes: maxBlobBytes, sseMaxGap: sseMaxGap),
            push: DiscoveryPush(enabled: pushEnabled, modes: pushModes, webpushVapidPubkey: vapid),
            oidc: oidc
        ))
    }

    private static func stringArray(_ value: JSONValue?) -> [String]? {
        guard let items = value?.arrayValue else { return nil }
        var out: [String] = []
        out.reserveCapacity(items.count)
        for item in items {
            guard let str = item.stringValue else { return nil }
            out.append(str)
        }
        return out
    }
}

public struct DiscoveryParseError: Error, Equatable, Sendable {
    public let message: String
    public init(_ message: String) { self.message = message }
}

/// Protocol version-skew check against `[APP_MIN_PROTO, APP_MAX_PROTO]` (`[1, 2]`, §3.4).
public enum ProtocolCompatibility: Equatable, Sendable {
    case compatible(negotiatedVersion: Int)
    case serverTooOld
    case serverTooNew
    case invalidRange

    public var isCompatible: Bool {
        if case .compatible = self { return true }
        return false
    }

    public static func evaluate(
        protocolVersion: Int,
        minProtocolVersion: Int,
        appMin: Int = ImpromptuConstants.appMinProtocolVersion,
        appMax: Int = ImpromptuConstants.appMaxProtocolVersion
    ) -> ProtocolCompatibility {
        if minProtocolVersion > protocolVersion || protocolVersion < 0 || minProtocolVersion < 0 {
            return .invalidRange
        }
        if protocolVersion < appMin {
            return .serverTooOld
        }
        if minProtocolVersion > appMax {
            return .serverTooNew
        }
        return .compatible(negotiatedVersion: min(protocolVersion, appMax))
    }

    /// Returns a concise, user-facing upgrade notice when a paired server advertises a strict
    /// semver older than `minRecommended` (ignoring missing, non-semver, and `0.0.0` dev builds).
    public static func outdatedServerNotice(
        serverVersion: String?,
        minRecommended: String = ImpromptuConstants.minRecommendedServerVersion
    ) -> String? {
        guard let raw = serverVersion?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else {
            return nil
        }
        let normalized = raw.hasPrefix("v") ? String(raw.dropFirst()) : raw
        guard let parsed = UIBundleManifest.parseSemver(normalized),
              parsed != (0, 0, 0),
              let minimum = UIBundleManifest.parseSemver(minRecommended),
              parsed < minimum else {
            return nil
        }
        return "Server v\(parsed.0).\(parsed.1).\(parsed.2) · update to v\(minimum.0).\(minimum.1).\(minimum.2)+"
    }
}

/// Result of `server.probe` matching `task-204`'s `ServerProbeResult` 1:1.
public enum ServerProbeResult: Equatable, Sendable {
    case ok(baseURL: String, handshake: DiscoveryHandshake)
    case ssoRequired(baseURL: String, httpStatus: Int, location: String?)
    case legacy(baseURL: String, httpStatus: Int)
    case unreachable(baseURL: String, error: String, tlsFailed: Bool, isTransportFailure: Bool)

    public func toJSONValue() -> JSONValue {
        switch self {
        case let .ok(baseURL, handshake):
            return .object([
                "status": .string("ok"),
                "baseUrl": .string(baseURL),
                "handshake": handshake.toJSONValue(),
            ])
        case let .ssoRequired(baseURL, httpStatus, location):
            var dict: [String: JSONValue] = [
                "status": .string("sso_required"),
                "baseUrl": .string(baseURL),
                "httpStatus": .int(Int64(httpStatus)),
            ]
            if let location, !location.isEmpty {
                dict["location"] = .string(location)
            }
            return .object(dict)
        case let .legacy(baseURL, httpStatus):
            return .object([
                "status": .string("legacy"),
                "baseUrl": .string(baseURL),
                "httpStatus": .int(Int64(httpStatus)),
            ])
        case let .unreachable(baseURL, error, tlsFailed, _):
            var dict: [String: JSONValue] = [
                "status": .string("unreachable"),
                "baseUrl": .string(baseURL),
                "error": .string(error),
            ]
            if tlsFailed {
                dict["tlsFailed"] = .bool(true)
            }
            return .object(dict)
        }
    }
}

/// Canonical typed error codes for `pair.exchange` matching `task-204`.
public enum PairErrorCode: String, Equatable, Sendable {
    case codeExpired = "code_expired"
    case codeBurned = "code_burned"
    case codeInvalid = "code_invalid"
    case rateLimited = "rate_limited"
    case identityMismatch = "identity_mismatch"
    case tlsFailed = "tls_failed"
    case networkError = "network_error"

    public var defaultMessage: String {
        switch self {
        case .codeExpired:
            return "This pairing code has expired. Generate a new code and try again."
        case .codeBurned:
            return "This pairing code was burned after too many failed attempts or was already used."
        case .codeInvalid:
            return "Pairing code is invalid."
        case .rateLimited:
            return "Too many pairing attempts. Wait a moment before trying again."
        case .identityMismatch:
            return "Server identity changed during pairing. Pairing was blocked."
        case .tlsFailed:
            return "TLS certificate verification failed."
        case .networkError:
            return "Could not complete pairing with the server."
        }
    }
}

public struct PairExchangeError: Error, Equatable, Sendable, CustomStringConvertible {
    public let code: PairErrorCode
    public let message: String

    public init(_ code: PairErrorCode, message: String? = nil) {
        self.code = code
        self.message = message ?? code.defaultMessage
    }

    public var description: String { message }
}

/// Scrubbed `pair.exchange` result returned to Zone A (never contains tokens).
public struct PairExchangeResult: Equatable, Sendable {
    public let pairingId: String
    public let deviceId: String
    public let instanceId: String
    public let principal: String
    public let scopes: [String]
    public let identityChanged: Bool
    public let deviceChanged: Bool

    public init(
        pairingId: String,
        deviceId: String,
        instanceId: String,
        principal: String,
        scopes: [String],
        identityChanged: Bool = false,
        deviceChanged: Bool = false
    ) {
        self.pairingId = pairingId
        self.deviceId = deviceId
        self.instanceId = instanceId
        self.principal = principal
        self.scopes = scopes
        self.identityChanged = identityChanged
        self.deviceChanged = deviceChanged
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "pairingId": .string(pairingId.lowercased()),
            "deviceId": .string(deviceId),
            "instanceId": .string(instanceId),
            "principal": .string(principal),
            "scopes": .array(scopes.map(JSONValue.string)),
            "identityChanged": .bool(identityChanged),
            "deviceChanged": .bool(deviceChanged),
        ])
    }
}

/// Raw token pair returned by `POST /api/auth/pair/exchange` and `POST /api/auth/token`.
public struct TokenPairResponse: Equatable, Sendable, CustomDebugStringConvertible {
    public let deviceId: String
    public let instanceId: String
    public let principal: String
    public let scopes: [String]
    public let accessToken: String
    public let accessExpiresIn: Int64
    public let refreshToken: String
    public let refreshExpiresIn: Int64

    public var debugDescription: String {
        "TokenPairResponse(deviceId: \(deviceId), instanceId: \(instanceId), tokens: <redacted>)"
    }
}

/// Parsed, validated `HttpOnly` `imp_ui_session` cookie from `POST /api/auth/session` (§4.2).
public struct SessionCookie: Equatable, Sendable, CustomDebugStringConvertible {
    public let name: String
    public let value: String
    public let domain: String
    public let path: String
    public let isHTTPOnly: Bool
    public let isSecure: Bool
    public let sameSite: String?
    public let expiresAtMs: Int64

    public var debugDescription: String {
        "SessionCookie(name: \(name), domain: \(domain), path: \(path), httpOnly: \(isHTTPOnly), secure: \(isSecure), expiresAtMs: \(expiresAtMs))"
    }

    /// Parses `imp_ui_session` from a `Set-Cookie` header (supporting comma-joined headers),
    /// enforcing `HttpOnly`, host-only domain binding, and `Secure` on HTTPS origins.
    public static func parse(
        setCookieHeader: String,
        serverURL: NormalizedServerURL,
        fallbackExpiresAtMs: Int64,
        nowMs: Int64
    ) -> SessionCookie? {
        for rawCookie in splitSetCookieHeader(setCookieHeader) {
            let parts = rawCookie.split(separator: ";", omittingEmptySubsequences: false)
            guard let first = parts.first,
                  let eq = first.firstIndex(of: "=") else {
                continue
            }
            let name = first[..<eq].trimmingCharacters(in: .whitespaces)
            guard name == ImpromptuConstants.sessionCookieName else { continue }
            let value = first[first.index(after: eq)...].trimmingCharacters(in: .whitespaces)
            guard !value.isEmpty,
                  !value.unicodeScalars.contains(where: { $0.value <= 0x20 || $0.value == 0x7F }) else {
                return nil
            }

            var httpOnly = false
            var secure = false
            var path = serverURL.basePath.isEmpty ? "/" : serverURL.basePath
            var sameSite: String?
            var maxAge: Int64?
            var explicitDomain: String?

            for attrSlice in parts.dropFirst() {
                let attr = attrSlice.trimmingCharacters(in: .whitespaces)
                if attr.isEmpty { continue }
                if let attrEq = attr.firstIndex(of: "=") {
                    let key = attr[..<attrEq].trimmingCharacters(in: .whitespaces).lowercased()
                    let val = attr[attr.index(after: attrEq)...].trimmingCharacters(in: .whitespaces)
                    switch key {
                    case "path":
                        if val.hasPrefix("/") { path = val }
                    case "max-age":
                        maxAge = Int64(val)
                    case "samesite":
                        sameSite = val
                    case "domain":
                        explicitDomain = val.lowercased()
                    default:
                        break
                    }
                } else {
                    switch attr.lowercased() {
                    case "httponly": httpOnly = true
                    case "secure": secure = true
                    default: break
                    }
                }
            }

            guard httpOnly else { return nil }
            if serverURL.isHTTPS && !secure {
                return nil
            }
            // WKWebView never sends a `Secure` cookie over cleartext LAN/loopback `http://`;
            // fail closed instead of silently injecting an unusable session cookie.
            if !serverURL.isHTTPS && secure {
                return nil
            }
            if let explicitDomain {
                let stripped = explicitDomain.hasPrefix(".") ? String(explicitDomain.dropFirst()) : explicitDomain
                guard stripped == serverURL.origin.host else { return nil }
            }
            let expectedPath = serverURL.basePath.isEmpty ? "/" : serverURL.basePath
            if !serverURL.basePath.isEmpty,
               path != expectedPath && !path.hasPrefix(expectedPath + "/") {
                return nil
            }
            let expiresAtMs: Int64
            if let maxAge {
                guard maxAge > 0 else { return nil }
                expiresAtMs = saturatingAddMs(nowMs, seconds: maxAge)
            } else {
                expiresAtMs = fallbackExpiresAtMs
            }

            return SessionCookie(
                name: name,
                value: value,
                domain: serverURL.origin.host,
                path: path,
                isHTTPOnly: true,
                isSecure: secure,
                sameSite: sameSite,
                expiresAtMs: expiresAtMs
            )
        }
        return nil
    }

    public func makeHTTPCookie(nowMs: Int64 = EpochClock.nowMs()) -> HTTPCookie? {
        let scheme = isSecure ? "https" : "http"
        let hostForURL = domain.contains(":") ? "[\(domain)]" : domain
        let maxAge = max(1, (expiresAtMs - nowMs) / 1_000)
        var header = "\(name)=\(value); HttpOnly; Path=\(path); Max-Age=\(maxAge)"
        if let sameSite, !sameSite.isEmpty {
            header += "; SameSite=\(sameSite)"
        }
        if isSecure {
            header += "; Secure"
        }
        if let url = URL(string: "\(scheme)://\(hostForURL)\(path)"),
           let parsed = HTTPCookie.cookies(
               withResponseHeaderFields: ["Set-Cookie": header],
               for: url
           ).first(where: { $0.name == name && $0.isHTTPOnly }) {
            return parsed
        }
        var props: [HTTPCookiePropertyKey: Any] = [
            .name: name,
            .value: value,
            .domain: domain,
            .path: path,
            .expires: Date(timeIntervalSince1970: Double(expiresAtMs) / 1_000.0),
            HTTPCookiePropertyKey("HttpOnly"): "TRUE",
        ]
        if isSecure {
            props[.secure] = "TRUE"
        }
        #if canImport(Darwin)
        if let sameSite {
            switch sameSite.lowercased() {
            case "lax":
                props[.sameSitePolicy] = HTTPCookieStringPolicy.sameSiteLax
            case "strict":
                props[.sameSitePolicy] = HTTPCookieStringPolicy.sameSiteStrict
            default:
                break
            }
        }
        #endif
        return HTTPCookie(properties: props)
    }

    /// Splits a comma-joined `Set-Cookie` header without breaking `Expires=Wed, 21 Oct ...`.
    private static func splitSetCookieHeader(_ header: String) -> [String] {
        var result: [String] = []
        var start = header.startIndex
        var idx = header.startIndex
        while idx < header.endIndex {
            if header[idx] == "," {
                let after = header.index(after: idx)
                let tail = header[after...].drop(while: { $0 == " " || $0 == "\t" })
                let nextSemi = tail.firstIndex(of: ";") ?? tail.endIndex
                let nextComma = tail.firstIndex(of: ",") ?? tail.endIndex
                let boundary = min(nextSemi, nextComma)
                if let eq = tail[..<boundary].firstIndex(of: "="),
                   eq > tail.startIndex,
                   !tail[..<eq].contains(" ") {
                    result.append(String(header[start..<idx]))
                    start = after
                }
            }
            idx = header.index(after: idx)
        }
        if start < header.endIndex {
            result.append(String(header[start...]))
        }
        return result
    }
}

public struct SessionMintResult: Equatable, Sendable {
    public let cookie: SessionCookie
    public let deviceId: String
    public let principal: String
    public let scopes: [String]
    public let expiresInSeconds: Int64
    public let expiresAtMs: Int64
}

/// Distinguishes offline/transient failures (zero wipe) from confirmed online `401`
/// refresh expiry (HTTP cache + `offline_shell` only) and remote revocation (full wipe).
public enum AuthError: Error, Equatable, Sendable, CustomStringConvertible {
    case offlineOrTransport(message: String, tlsFailed: Bool)
    case rateLimited(retryAfterSeconds: Int?)
    case serverError(status: Int, message: String)
    case expired(message: String)
    case revoked(message: String)
    case identityMismatch
    case missingCredentials
    case invalidResponse(String)
    case storageFailure(String)
    case cancelled

    public var isTransientOrOffline: Bool {
        switch self {
        case .offlineOrTransport, .rateLimited, .serverError, .cancelled:
            return true
        case .expired, .revoked, .identityMismatch, .missingCredentials, .invalidResponse, .storageFailure:
            return false
        }
    }

    public var description: String {
        switch self {
        case let .offlineOrTransport(message, _): return message
        case .rateLimited: return "Too many authentication requests; retry later."
        case let .serverError(status, message): return "Server returned HTTP \(status): \(message)"
        case let .expired(message): return message
        case let .revoked(message): return message
        case .identityMismatch: return "Server instance_id does not match this pairing."
        case .missingCredentials: return "Device credentials are missing; re-pair required."
        case let .invalidResponse(message): return message
        case let .storageFailure(message): return message
        case .cancelled: return "Authentication request was cancelled."
        }
    }
}

/// Native HTTP client for Impromptu discovery, pairing, token rotation, session cookies,
/// device revocation, and optional feedback submission (§3.1, §4.2, §4.3, §6).
public struct ImpromptuAPIClient: Sendable {
    private static let redirectStatuses: Set<Int> = [301, 302, 303, 307, 308]

    public let transport: HTTPTransport
    public let appVersion: String

    public init(
        transport: HTTPTransport = URLSessionHTTPTransport(),
        appVersion: String = ImpromptuConstants.defaultAppVersion
    ) {
        self.transport = transport
        self.appVersion = appVersion
    }

    /// Probes `<base>/.well-known/impromptu`, falling back to `<base>/api/hello` on `404`,
    /// following a single same-origin `StaticUiHost` (`role: "ui"`) `/stores/<id>` mount when
    /// advertised, and checking `/readyz` on double-`404` to detect pre-M1 legacy servers (§3.1, §3.4).
    public func probeServer(
        rawBaseURL: String,
        timeoutMs: Int? = nil,
        proxyHeaders: [String: String] = [:]
    ) async -> ServerProbeResult {
        let serverURL: NormalizedServerURL
        do {
            serverURL = try NormalizedServerURL.parse(rawBaseURL, requireExplicitScheme: false)
        } catch {
            return .unreachable(
                baseURL: rawBaseURL.trimmingCharacters(in: .whitespacesAndNewlines),
                error: "\(error)",
                tlsFailed: false,
                isTransportFailure: false
            )
        }
        let baseURL = serverURL.baseURLString
        let clampedMs = min(
            max(timeoutMs ?? ImpromptuConstants.defaultProbeTimeoutMs, 100),
            ImpromptuConstants.maxProbeTimeoutMs
        )
        let timeoutSeconds = Double(clampedMs) / 1_000.0
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Accept"] = "application/json"

        return await probeResolvedServer(
            serverURL: serverURL,
            reportedBaseURL: baseURL,
            endpointPrefix: "",
            headers: headers,
            timeoutSeconds: timeoutSeconds,
            allowUIStoreHop: true
        )
    }

    private func probeResolvedServer(
        serverURL: NormalizedServerURL,
        reportedBaseURL: String,
        endpointPrefix: String,
        headers: [String: String],
        timeoutSeconds: TimeInterval,
        allowUIStoreHop: Bool
    ) async -> ServerProbeResult {
        for suffix in ["/.well-known/impromptu", "/api/hello"] {
            guard let url = serverURL.endpointURL("\(endpointPrefix)\(suffix)") else {
                return .unreachable(baseURL: reportedBaseURL, error: "Malformed discovery URL.", tlsFailed: false, isTransportFailure: false)
            }
            let response: HTTPResponse
            do {
                response = try await transport.send(HTTPRequest(
                    url: url,
                    method: .get,
                    headers: headers,
                    timeoutSeconds: timeoutSeconds,
                    maxResponseBytes: ImpromptuConstants.maxEnvelopeBytes
                ))
            } catch {
                let classified = HTTPTransportError.classify(error)
                return .unreachable(
                    baseURL: reportedBaseURL,
                    error: classified.description,
                    tlsFailed: classified.isTLSFailure,
                    isTransportFailure: !classified.isTLSFailure
                )
            }

            if Self.redirectStatuses.contains(response.statusCode) {
                let loc = response.header("location")?.trimmingCharacters(in: .whitespacesAndNewlines)
                return .ssoRequired(
                    baseURL: reportedBaseURL,
                    httpStatus: response.statusCode,
                    location: (loc?.isEmpty == false) ? loc : nil
                )
            }
            if response.statusCode == 404 {
                continue
            }
            if (500...599).contains(response.statusCode) {
                return .unreachable(
                    baseURL: reportedBaseURL,
                    error: "Discovery endpoint returned HTTP \(response.statusCode).",
                    tlsFailed: false,
                    isTransportFailure: false
                )
            }
            if Self.isHTMLResponse(response) {
                return .ssoRequired(baseURL: reportedBaseURL, httpStatus: response.statusCode, location: nil)
            }
            if response.statusCode != 200 {
                return .unreachable(
                    baseURL: reportedBaseURL,
                    error: "Discovery endpoint returned HTTP \(response.statusCode).",
                    tlsFailed: false,
                    isTransportFailure: false
                )
            }
            if let uiHelloResult = Self.parseStaticUIHostHello(data: response.body, serverURL: serverURL) {
                guard allowUIStoreHop else {
                    return .unreachable(
                        baseURL: reportedBaseURL,
                        error: "Proxied store returned a nested UI host discovery response.",
                        tlsFailed: false,
                        isTransportFailure: false
                    )
                }
                switch uiHelloResult {
                case let .failure(err):
                    return .unreachable(
                        baseURL: reportedBaseURL,
                        error: err.message,
                        tlsFailed: false,
                        isTransportFailure: false
                    )
                case let .success(uiHello):
                    return await probeStaticUIHostStore(
                        uiHello: uiHello,
                        serverURL: serverURL,
                        reportedBaseURL: reportedBaseURL,
                        headers: headers,
                        timeoutSeconds: timeoutSeconds
                    )
                }
            }
            switch DiscoveryHandshake.parse(data: response.body) {
            case let .success(handshake):
                return .ok(baseURL: reportedBaseURL, handshake: handshake)
            case let .failure(parseErr):
                return .unreachable(
                    baseURL: reportedBaseURL,
                    error: parseErr.message,
                    tlsFailed: false,
                    isTransportFailure: false
                )
            }
        }

        // Only probe /readyz for pre-M1 legacy detection on the top-level host, never on /stores/<id>.
        if allowUIStoreHop, let readyURL = serverURL.endpointURL("/readyz") {
            do {
                let ready = try await transport.send(HTTPRequest(
                    url: readyURL,
                    method: .get,
                    headers: headers,
                    timeoutSeconds: timeoutSeconds
                ))
                if Self.redirectStatuses.contains(ready.statusCode) {
                    let loc = ready.header("location")?.trimmingCharacters(in: .whitespacesAndNewlines)
                    return .ssoRequired(baseURL: reportedBaseURL, httpStatus: ready.statusCode, location: loc)
                }
                if ready.statusCode == 200 && !Self.isHTMLResponse(ready) {
                    return .legacy(baseURL: reportedBaseURL, httpStatus: 404)
                }
            } catch {
                let classified = HTTPTransportError.classify(error)
                return .unreachable(
                    baseURL: reportedBaseURL,
                    error: classified.description,
                    tlsFailed: classified.isTLSFailure,
                    isTransportFailure: !classified.isTLSFailure
                )
            }
        }
        return .unreachable(
            baseURL: reportedBaseURL,
            error: "Discovery endpoint returned HTTP 404.",
            tlsFailed: false,
            isTransportFailure: false
        )
    }

    private func probeStaticUIHostStore(
        uiHello: StaticUIHostHello,
        serverURL: NormalizedServerURL,
        reportedBaseURL: String,
        headers: [String: String],
        timeoutSeconds: TimeInterval
    ) async -> ServerProbeResult {
        guard !uiHello.proxiedStoreIds.isEmpty else {
            let reason = uiHello.hasExternalStores
                ? "UI host exposes only cross-origin direct stores; enter the Store URL directly."
                : "UI host has no configured stores."
            return .unreachable(
                baseURL: reportedBaseURL,
                error: reason,
                tlsFailed: false,
                isTransportFailure: false
            )
        }

        var preferred = uiHello.preferredStoreId
        if preferred == nil && (uiHello.proxiedStoreIds.count > 1 || uiHello.hasExternalStores) {
            switch await fetchSameOriginConfigPreferredStore(
                serverURL: serverURL,
                headers: headers,
                timeoutSeconds: timeoutSeconds
            ) {
            case let .success(configPreferred):
                preferred = configPreferred
            case let .failure(err):
                return .unreachable(
                    baseURL: reportedBaseURL,
                    error: err.message,
                    tlsFailed: false,
                    isTransportFailure: false
                )
            }
        }

        let selectedStoreId: String
        if let preferred {
            guard uiHello.proxiedStoreIds.contains(preferred) else {
                let reason = uiHello.externalStoreIds.contains(preferred)
                    ? "UI host default store '\(preferred)' is cross-origin; enter the Store URL directly."
                    : "UI host default store '\(preferred)' is not an active same-origin store."
                return .unreachable(
                    baseURL: reportedBaseURL,
                    error: reason,
                    tlsFailed: false,
                    isTransportFailure: false
                )
            }
            selectedStoreId = preferred
        } else if uiHello.proxiedStoreIds.contains("default") {
            selectedStoreId = "default"
        } else {
            selectedStoreId = uiHello.proxiedStoreIds[0]
        }

        let storeProbe = await probeResolvedServer(
            serverURL: serverURL,
            reportedBaseURL: reportedBaseURL,
            endpointPrefix: "/stores/\(selectedStoreId)",
            headers: headers,
            timeoutSeconds: timeoutSeconds,
            allowUIStoreHop: false
        )
        guard case let .ok(_, storeHandshake) = storeProbe else {
            return storeProbe
        }
        let innerPrefix = storeHandshake.storeApiPrefix ?? StoreHttpProtocol.apiPrefix
        guard let proxiedPrefix = StoreHttpProtocol.storeApiPrefix(
            forProxiedStoreId: selectedStoreId,
            innerPrefix: innerPrefix
        ) else {
            return .unreachable(
                baseURL: reportedBaseURL,
                error: "Proxied store advertised an invalid store_api_prefix.",
                tlsFailed: false,
                isTransportFailure: false
            )
        }
        let merged = DiscoveryHandshake(
            role: storeHandshake.role ?? "store",
            instanceId: storeHandshake.instanceId,
            displayName: storeHandshake.displayName,
            protocolVersion: storeHandshake.protocolVersion,
            minProtocolVersion: storeHandshake.minProtocolVersion,
            serverVersion: storeHandshake.serverVersion,
            storeApiPrefix: proxiedPrefix,
            uiVersion: storeHandshake.uiVersion == "none" ? uiHello.uiVersion : storeHandshake.uiVersion,
            assetManifestHash: storeHandshake.assetManifestHash == "none"
                ? uiHello.assetManifestHash
                : storeHandshake.assetManifestHash,
            schemaVersion: storeHandshake.schemaVersion,
            minClientSchema: storeHandshake.minClientSchema,
            basePath: uiHello.basePath,
            authModes: storeHandshake.authModes,
            capabilities: storeHandshake.capabilities,
            limits: storeHandshake.limits,
            push: storeHandshake.push,
            oidc: Self.rewriteProxiedStoreOIDC(
                storeHandshake.oidc,
                hostBasePath: uiHello.basePath,
                storeId: selectedStoreId
            )
        )
        return .ok(baseURL: reportedBaseURL, handshake: merged)
    }

    private func fetchSameOriginConfigPreferredStore(
        serverURL: NormalizedServerURL,
        headers: [String: String],
        timeoutSeconds: TimeInterval
    ) async -> Result<String?, DiscoveryParseError> {
        guard let configURL = serverURL.endpointURL("/config.json") else {
            return .success(nil)
        }
        guard let response = try? await transport.send(HTTPRequest(
            url: configURL,
            method: .get,
            headers: headers,
            timeoutSeconds: timeoutSeconds,
            maxResponseBytes: ImpromptuConstants.maxEnvelopeBytes
        )) else {
            return .success(nil)
        }
        if response.statusCode == 404 || response.statusCode == 204 {
            return .success(nil)
        }
        if Self.redirectStatuses.contains(response.statusCode) || response.statusCode != 200 || Self.isHTMLResponse(response) {
            return .failure(DiscoveryParseError("UI host /config.json returned HTTP \(response.statusCode)."))
        }
        guard let json = try? JSONValue.parse(
            data: response.body,
            maxBytes: ImpromptuConstants.maxEnvelopeBytes,
            maxDepth: ImpromptuConstants.maxEnvelopeDepth,
            rejectTier1Keys: true
        ),
        let obj = json.objectValue else {
            return .failure(DiscoveryParseError("UI host /config.json is not a valid JSON object."))
        }
        return Self.extractPreferredStoreId(from: obj)
    }

    private struct StaticUIHostHello {
        let uiVersion: String
        let assetManifestHash: String
        let basePath: String
        let proxiedStoreIds: [String]
        let externalStoreIds: [String]
        let preferredStoreId: String?

        var hasExternalStores: Bool { !externalStoreIds.isEmpty }
    }

    private static func parseStaticUIHostHello(
        data: Data,
        serverURL: NormalizedServerURL
    ) -> Result<StaticUIHostHello, DiscoveryParseError>? {
        guard let json = try? JSONValue.parse(
            data: data,
            maxBytes: ImpromptuConstants.maxEnvelopeBytes,
            maxDepth: ImpromptuConstants.maxEnvelopeDepth,
            rejectTier1Keys: true
        ),
        let obj = json.objectValue,
        obj["service"]?.stringValue == ImpromptuConstants.serviceName,
        obj["role"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines) == "ui",
        (obj["instance_id"] == nil || obj["instance_id"]?.isNull == true) else {
            return nil
        }
        guard let protoRaw = obj["protocol_version"]?.safeInt64Value,
              protoRaw >= 0, protoRaw <= Int64(Int32.max),
              let minProtoRaw = obj["min_protocol_version"]?.safeInt64Value,
              minProtoRaw >= 0, minProtoRaw <= Int64(Int32.max),
              ProtocolCompatibility.evaluate(
                  protocolVersion: Int(protoRaw),
                  minProtocolVersion: Int(minProtoRaw)
              ).isCompatible else {
            return .failure(DiscoveryParseError("UI host protocol version is incompatible."))
        }
        guard let rawUI = obj["ui_version"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawUI.isEmpty,
              let rawHash = obj["asset_manifest_hash"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawHash.isEmpty else {
            return .failure(DiscoveryParseError("UI host ui_version or asset_manifest_hash is missing."))
        }
        guard let rawBP = obj["base_path"]?.stringValue,
              let basePath = try? NormalizedServerURL.normalizeBasePath(rawBP),
              basePath == serverURL.basePath else {
            return .failure(DiscoveryParseError("UI host base_path does not match requested URL."))
        }
        guard let rawStores = obj["stores"]?.arrayValue else {
            return .failure(DiscoveryParseError("UI host stores list is missing."))
        }
        if rawStores.isEmpty {
            return .failure(DiscoveryParseError("UI host has no configured stores."))
        }
        var seen = Set<String>()
        var proxiedIds: [String] = []
        var externalIds: [String] = []
        for entry in rawStores {
            guard let item = entry.objectValue,
                  let storeId = item["id"]?.stringValue,
                  StoreConnectionPool.isValidStoreId(storeId),
                  seen.insert(storeId).inserted,
                  let rawURL = item["url"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !rawURL.isEmpty else {
                return .failure(DiscoveryParseError("UI host advertised an invalid store descriptor."))
            }
            let proxied: Bool
            if let rawProxied = item["proxied"], !rawProxied.isNull {
                guard let flag = rawProxied.boolValue else {
                    return .failure(DiscoveryParseError("UI host store proxied flag must be a boolean."))
                }
                proxied = flag
            } else {
                proxied = false
            }
            if proxied {
                var cleanURL = rawURL
                while cleanURL.count > 1 && cleanURL.hasSuffix("/") {
                    cleanURL.removeLast()
                }
                let unprefixed = "/stores/\(storeId)"
                let prefixed = basePath.isEmpty ? unprefixed : "\(basePath)\(unprefixed)"
                guard cleanURL == prefixed || cleanURL == unprefixed else {
                    return .failure(DiscoveryParseError("UI host proxied store '\(storeId)' URL must match '\(prefixed)'."))
                }
                proxiedIds.append(storeId)
            } else {
                guard !rawURL.hasPrefix("/"),
                      (try? NormalizedServerURL.parse(rawURL, requireExplicitScheme: true)) != nil else {
                    return .failure(DiscoveryParseError("UI host direct store '\(storeId)' URL is invalid."))
                }
                externalIds.append(storeId)
            }
        }
        switch extractPreferredStoreId(from: obj) {
        case let .failure(err):
            return .failure(err)
        case let .success(preferred):
            return .success(StaticUIHostHello(
                uiVersion: rawUI,
                assetManifestHash: rawHash,
                basePath: basePath,
                proxiedStoreIds: proxiedIds,
                externalStoreIds: externalIds,
                preferredStoreId: preferred
            ))
        }
    }

    private static func extractPreferredStoreId(
        from obj: [String: JSONValue]
    ) -> Result<String?, DiscoveryParseError> {
        var resolved: String?
        if let rawDefault = (obj["default_store"] ?? obj["defaultStore"]), !rawDefault.isNull {
            guard let str = rawDefault.stringValue, StoreConnectionPool.isValidStoreId(str) else {
                return .failure(DiscoveryParseError("UI host default_store is invalid."))
            }
            resolved = str
        }
        if let rawActive = (obj["active_store_id"] ?? obj["activeStoreId"]), !rawActive.isNull {
            guard let str = rawActive.stringValue, StoreConnectionPool.isValidStoreId(str) else {
                return .failure(DiscoveryParseError("UI host active_store_id is invalid."))
            }
            resolved = str
        }
        return .success(resolved)
    }

    private static func rewriteProxiedStoreOIDC(
        _ oidc: [String: JSONValue]?,
        hostBasePath: String,
        storeId: String
    ) -> [String: JSONValue]? {
        guard var out = oidc else { return nil }
        let mount = "/stores/\(storeId)"
        let fullMount = hostBasePath.isEmpty ? mount : "\(hostBasePath)\(mount)"
        for key in ["start_endpoint", "callback_endpoint", "exchange_endpoint", "authorization_endpoint"] {
            guard let raw = out[key]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                  raw.hasPrefix("/"),
                  !raw.hasPrefix("//") else {
                continue
            }
            let pathPart = raw.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? raw
            if pathPart == fullMount || pathPart.hasPrefix(fullMount + "/") {
                continue
            }
            if !hostBasePath.isEmpty && (pathPart == mount || pathPart.hasPrefix(mount + "/")) {
                out[key] = .string("\(hostBasePath)\(raw)")
            } else if !hostBasePath.isEmpty && pathPart.hasPrefix(hostBasePath + "/") {
                let tail = String(raw.dropFirst(hostBasePath.count))
                out[key] = .string("\(fullMount)\(tail)")
            } else {
                out[key] = .string("\(fullMount)\(raw)")
            }
        }
        return out
    }

    /// Calls `POST <storeMount>/api/auth/pair/exchange` (falling back to
    /// `POST <storeMount>/api/v1/auth/pair/exchange` on `404`) and verifies
    /// `instance_id == expectedInstanceId`.
    public func exchangePairing(
        serverURL: NormalizedServerURL,
        expectedInstanceId: String,
        code: String,
        deviceLabel: String,
        proxyHeaders: [String: String] = [:],
        storeMountPrefix: String? = nil
    ) async throws -> TokenPairResponse {
        guard let mount = StoreHttpProtocol.normalizeProxiedStoreMountPrefix(storeMountPrefix) else {
            throw PairExchangeError(.networkError, message: "Malformed store mount prefix.")
        }
        var payload: [String: JSONValue] = [
            "code": .string(code),
            "platform": .string(ImpromptuConstants.platformName),
            "app_version": .string(appVersion),
        ]
        if !deviceLabel.isEmpty {
            payload["device_label"] = .string(deviceLabel)
        }
        guard let body = try? JSONValue.object(payload).encodeData() else {
            throw PairExchangeError(.codeInvalid)
        }
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Content-Type"] = "application/json"
        headers["Accept"] = "application/json"

        let paths = ["\(mount)/api/auth/pair/exchange", "\(mount)/api/v1/auth/pair/exchange"]
        var lastResponse: HTTPResponse?
        for (idx, path) in paths.enumerated() {
            guard let url = serverURL.endpointURL(path) else {
                throw PairExchangeError(.networkError, message: "Malformed pairing URL.")
            }
            let response: HTTPResponse
            do {
                response = try await transport.send(HTTPRequest(
                    url: url,
                    method: .post,
                    headers: headers,
                    body: body,
                    timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0
                ))
            } catch {
                let classified = HTTPTransportError.classify(error)
                throw PairExchangeError(classified.isTLSFailure ? .tlsFailed : .networkError, message: classified.description)
            }
            lastResponse = response
            if response.statusCode == 404 && idx == 0 {
                continue
            }
            break
        }

        guard let response = lastResponse else {
            throw PairExchangeError(.networkError, message: "Could not complete pairing with the server.")
        }
        guard response.statusCode == 200 else {
            let code = Self.classifyPairHTTPError(status: response.statusCode, body: response.body)
            throw PairExchangeError(code)
        }
        guard let pair = Self.parseTokenPair(data: response.body) else {
            throw PairExchangeError(.networkError, message: "Server returned an invalid pairing response.")
        }
        guard pair.instanceId == expectedInstanceId else {
            throw PairExchangeError(.identityMismatch)
        }
        return pair
    }

    /// Calls `POST <storeMount>/api/auth/oidc/exchange` after `ASWebAuthenticationSession` PKCE callback (§4.3).
    public func exchangeOIDCCode(
        serverURL: NormalizedServerURL,
        expectedInstanceId: String?,
        code: String,
        codeVerifier: String,
        redirectURI: String,
        deviceLabel: String,
        proxyHeaders: [String: String] = [:],
        storeMountPrefix: String? = nil
    ) async throws -> TokenPairResponse {
        guard let mount = StoreHttpProtocol.normalizeProxiedStoreMountPrefix(storeMountPrefix),
              let url = serverURL.endpointURL("\(mount)/api/auth/oidc/exchange") else {
            throw AuthError.invalidResponse("Malformed OIDC exchange URL.")
        }
        let payload = JSONValue.object([
            "code": .string(code),
            "code_verifier": .string(codeVerifier),
            "redirect_uri": .string(redirectURI),
            "device_label": .string(deviceLabel),
            "platform": .string(ImpromptuConstants.platformName),
            "app_version": .string(appVersion),
        ])
        let body = try payload.encodeData()
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Content-Type"] = "application/json"
        headers["Accept"] = "application/json"
        let response: HTTPResponse
        do {
            response = try await transport.send(HTTPRequest(
                url: url,
                method: .post,
                headers: headers,
                body: body,
                timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0
            ))
        } catch {
            let classified = HTTPTransportError.classify(error)
            throw AuthError.offlineOrTransport(message: classified.description, tlsFailed: classified.isTLSFailure)
        }
        guard response.statusCode == 200,
              let pair = Self.parseTokenPair(data: response.body) else {
            throw AuthError.invalidResponse("OIDC token exchange failed (HTTP \(response.statusCode)).")
        }
        if let expectedInstanceId, pair.instanceId != expectedInstanceId {
            throw AuthError.identityMismatch
        }
        return pair
    }

    /// Calls `POST <storeMount>/api/auth/token` with `grant_type=refresh_token` (§4.2).
    public func refreshToken(
        serverURL: NormalizedServerURL,
        expectedInstanceId: String,
        refreshToken: String,
        proxyHeaders: [String: String] = [:],
        timeoutSeconds: TimeInterval? = nil,
        storeMountPrefix: String? = nil
    ) async throws -> TokenPairResponse {
        guard let mount = StoreHttpProtocol.normalizeProxiedStoreMountPrefix(storeMountPrefix),
              let url = serverURL.endpointURL("\(mount)/api/auth/token") else {
            throw AuthError.invalidResponse("Malformed token refresh URL.")
        }
        let payload = JSONValue.object([
            "grant_type": .string("refresh_token"),
            "refresh_token": .string(refreshToken),
        ])
        guard let body = try? payload.encodeData() else {
            throw AuthError.invalidResponse("Failed to encode refresh request.")
        }
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Content-Type"] = "application/json"
        headers["Accept"] = "application/json"

        let response: HTTPResponse
        do {
            response = try await transport.send(HTTPRequest(
                url: url,
                method: .post,
                headers: headers,
                body: body,
                timeoutSeconds: timeoutSeconds ?? (Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0),
                maxResponseBytes: 64 * 1024
            ))
        } catch {
            let classified = HTTPTransportError.classify(error)
            if case .cancelled = classified { throw AuthError.cancelled }
            throw AuthError.offlineOrTransport(message: classified.description, tlsFailed: classified.isTLSFailure)
        }

        if response.statusCode >= 500 {
            throw AuthError.serverError(status: response.statusCode, message: "Token refresh temporarily unavailable.")
        }
        if Self.redirectStatuses.contains(response.statusCode) || Self.isHTMLResponse(response) {
            throw AuthError.expired(message: "Proxy SSO session expired; sign in again.")
        }
        if response.statusCode == 429 {
            let retry = response.header("retry-after").flatMap { Int($0.trimmingCharacters(in: .whitespaces)) }
            throw AuthError.rateLimited(retryAfterSeconds: retry)
        }
        if response.statusCode == 401 {
            throw Self.classifyRefreshUnauthorized(body: response.body)
        }
        guard response.statusCode == 200 else {
            throw AuthError.expired(message: "Token refresh rejected (HTTP \(response.statusCode)).")
        }
        guard let pair = Self.parseTokenPair(data: response.body) else {
            throw AuthError.invalidResponse("Server returned an invalid token refresh payload.")
        }
        guard pair.instanceId == expectedInstanceId else {
            throw AuthError.identityMismatch
        }
        return pair
    }

    /// Calls `POST <storeMount>/api/auth/session` with `Authorization: Bearer <access_token>` and extracts
    /// the 15-minute `HttpOnly` `imp_ui_session` cookie (§4.2).
    public func mintSession(
        serverURL: NormalizedServerURL,
        accessToken: String,
        nowMs: Int64,
        proxyHeaders: [String: String] = [:],
        storeMountPrefix: String? = nil
    ) async throws -> SessionMintResult {
        guard let mount = StoreHttpProtocol.normalizeProxiedStoreMountPrefix(storeMountPrefix),
              let url = serverURL.endpointURL("\(mount)/api/auth/session") else {
            throw AuthError.invalidResponse("Malformed session URL.")
        }
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Authorization"] = "Bearer \(accessToken)"
        headers["Accept"] = "application/json"

        let response: HTTPResponse
        do {
            response = try await transport.send(HTTPRequest(
                url: url,
                method: .post,
                headers: headers,
                timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0
            ))
        } catch {
            let classified = HTTPTransportError.classify(error)
            if case .cancelled = classified { throw AuthError.cancelled }
            throw AuthError.offlineOrTransport(message: classified.description, tlsFailed: classified.isTLSFailure)
        }

        if response.statusCode >= 500 {
            throw AuthError.serverError(status: response.statusCode, message: "Session endpoint temporarily unavailable.")
        }
        if Self.redirectStatuses.contains(response.statusCode) || Self.isHTMLResponse(response) {
            throw AuthError.expired(message: "Proxy SSO session expired; sign in again.")
        }
        if response.statusCode == 429 {
            let retry = response.header("retry-after").flatMap { Int($0.trimmingCharacters(in: .whitespaces)) }
            throw AuthError.rateLimited(retryAfterSeconds: retry)
        }
        if response.statusCode == 401 {
            if case let .revoked(message) = Self.classifyRefreshUnauthorized(body: response.body) {
                throw AuthError.revoked(message: message)
            }
            throw AuthError.expired(message: "Access token rejected (HTTP 401).")
        }
        guard response.statusCode == 200 else {
            throw AuthError.expired(message: "Session endpoint rejected request (HTTP \(response.statusCode)).")
        }
        guard let json = try? JSONValue.parse(data: response.body, rejectTier1Keys: false),
              let obj = json.objectValue,
              obj["ok"]?.boolValue == true,
              let deviceId = obj["device_id"]?.stringValue, !deviceId.isEmpty,
              let principal = obj["principal"]?.stringValue, !principal.isEmpty,
              let scopeItems = obj["scopes"]?.arrayValue,
              let expiresIn = obj["expires_in"]?.safeInt64Value, expiresIn > 0 else {
            throw AuthError.invalidResponse("Invalid session response body.")
        }
        var scopes: [String] = []
        for item in scopeItems {
            guard let s = item.stringValue else {
                throw AuthError.invalidResponse("Invalid session scopes.")
            }
            scopes.append(s)
        }
        let localExpiry = saturatingAddMs(nowMs, seconds: expiresIn)
        let serverExpiry = obj["expires_at_ms"]?.safeInt64Value
        let effectiveExpiry = serverExpiry.map { min($0, localExpiry) } ?? localExpiry
        guard let setCookie = response.header("set-cookie"),
              let cookie = SessionCookie.parse(
                  setCookieHeader: setCookie,
                  serverURL: serverURL,
                  fallbackExpiresAtMs: effectiveExpiry,
                  nowMs: nowMs
              ) else {
            throw AuthError.invalidResponse("Missing or invalid HttpOnly imp_ui_session Set-Cookie header.")
        }
        return SessionMintResult(
            cookie: cookie,
            deviceId: deviceId,
            principal: principal,
            scopes: scopes,
            expiresInSeconds: expiresIn,
            expiresAtMs: min(effectiveExpiry, cookie.expiresAtMs)
        )
    }

    /// Best-effort `DELETE <storeMount>/api/auth/devices/{device_id}` (2 s timeout, §3.5 & §4.2).
    public func revokeDevice(
        serverURL: NormalizedServerURL,
        deviceId: String,
        accessToken: String,
        proxyHeaders: [String: String] = [:],
        storeMountPrefix: String? = nil
    ) async -> Bool {
        var allowed = CharacterSet.alphanumerics
        allowed.insert(charactersIn: "-._~")
        guard let mount = StoreHttpProtocol.normalizeProxiedStoreMountPrefix(storeMountPrefix),
              !deviceId.isEmpty,
              !accessToken.isEmpty,
              let encodedId = deviceId.addingPercentEncoding(withAllowedCharacters: allowed),
              let url = serverURL.endpointURL("\(mount)/api/auth/devices/\(encodedId)") else {
            return false
        }
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Authorization"] = "Bearer \(accessToken)"
        headers["Accept"] = "application/json"
        do {
            let response = try await transport.send(HTTPRequest(
                url: url,
                method: .delete,
                headers: headers,
                timeoutSeconds: Double(ImpromptuConstants.revokeTimeoutMs) / 1_000.0
            ))
            return response.statusCode == 200 || response.statusCode == 204
        } catch {
            return false
        }
    }

    /// Attachment payload uploaded to Direct-Store `/api/v1/blobs` during feedback submission.
    public struct FeedbackBlobAttachment: Equatable, Sendable {
        public let data: Data
        public let filename: String
        public let mimeType: String

        public init(data: Data, filename: String, mimeType: String) {
            self.data = data
            self.filename = filename
            self.mimeType = mimeType
        }
    }

    /// Feedback submission targeting Direct-Store (`/api/v1/blobs` + `/api/v1/commit`) when
    /// `useDirectStore == true`, legacy monolith `POST /api/feedback` when `useDirectStore == false`,
    /// or `POST /api/feedback` with `404` fallback to Direct-Store when `useDirectStore == nil`.
    /// Callers retrying the same `idempotencyKey` must pass the same `createdAtMs` to avoid `409 E_IDEMPOTENCY_MISMATCH`.
    public func submitFeedback(
        serverURL: NormalizedServerURL,
        accessToken: String,
        summary: String,
        idempotencyKey: String,
        proxyHeaders: [String: String] = [:],
        principal: String? = nil,
        createdAtMs: Int64? = nil,
        useDirectStore: Bool? = nil,
        attachments: [FeedbackBlobAttachment] = [],
        storeApiPrefix: String = StoreHttpProtocol.apiPrefix
    ) async -> Bool {
        let trimmedSummary = summary.trimmingCharacters(in: .whitespacesAndNewlines)
        let firstLine = trimmedSummary.split(whereSeparator: \.isNewline).first.map(String.init) ?? trimmedSummary
        let titleCandidate = String(firstLine.prefix(120)).trimmingCharacters(in: .whitespacesAndNewlines)
        let title = titleCandidate.isEmpty ? "iOS companion report" : titleCandidate
        let effectiveCreatedMs = createdAtMs ?? EpochClock.nowMs()

        if useDirectStore == true {
            return await submitFeedbackDirectStore(
                serverURL: serverURL,
                accessToken: accessToken,
                title: title,
                body: summary,
                clientOpId: idempotencyKey,
                createdAtMs: effectiveCreatedMs,
                principal: principal,
                proxyHeaders: proxyHeaders,
                attachments: attachments,
                storeApiPrefix: storeApiPrefix
            )
        }

        guard let url = serverURL.endpointURL("/api/feedback") else { return false }
        let payload = JSONValue.object([
            "title": .string(title),
            "body": .string(summary),
            "context": .object([
                "source": .string("ios-companion"),
                "app_version": .string(appVersion),
            ]),
        ])
        guard let body = try? payload.encodeData() else { return false }
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Authorization"] = "Bearer \(accessToken)"
        headers["Content-Type"] = "application/json"
        headers["Accept"] = "application/json"
        headers["Idempotency-Key"] = idempotencyKey
        do {
            let response = try await transport.send(HTTPRequest(
                url: url,
                method: .post,
                headers: headers,
                body: body,
                timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0
            ))
            if (200...299).contains(response.statusCode) {
                return true
            }
            if useDirectStore == nil && (response.statusCode == 404 || response.statusCode == 405 || response.statusCode == 501) {
                return await submitFeedbackDirectStore(
                    serverURL: serverURL,
                    accessToken: accessToken,
                    title: title,
                    body: summary,
                    clientOpId: idempotencyKey,
                    createdAtMs: effectiveCreatedMs,
                    principal: principal,
                    proxyHeaders: proxyHeaders,
                    attachments: attachments,
                    storeApiPrefix: storeApiPrefix
                )
            }
            return false
        } catch {
            return false
        }
    }

    private func submitFeedbackDirectStore(
        serverURL: NormalizedServerURL,
        accessToken: String,
        title: String,
        body: String,
        clientOpId: String,
        createdAtMs: Int64,
        principal: String?,
        proxyHeaders: [String: String],
        attachments: [FeedbackBlobAttachment],
        storeApiPrefix: String
    ) async -> Bool {
        let prefix = (try? NormalizedServerURL.normalizeBasePath(storeApiPrefix))
            .flatMap { $0.isEmpty ? nil : $0 } ?? StoreHttpProtocol.apiPrefix
        guard let commitURL = serverURL.endpointURL("\(prefix)/commit") else {
            return false
        }
        let baseHeaders = buildDirectStoreHeaders(
            accessToken: accessToken,
            principal: principal,
            proxyHeaders: proxyHeaders
        )

        var uploadedAttachments: [JSONValue] = []
        uploadedAttachments.reserveCapacity(attachments.count)
        if !attachments.isEmpty {
            guard let blobsURL = serverURL.endpointURL("\(prefix)/blobs") else {
                return false
            }
            for item in attachments {
                var blobHeaders = baseHeaders
                blobHeaders["Content-Type"] = item.mimeType
                blobHeaders["Accept"] = "application/json"
                do {
                    let resp = try await transport.send(HTTPRequest(
                        url: blobsURL,
                        method: .post,
                        headers: blobHeaders,
                        body: item.data,
                        timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0
                    ))
                    guard (200...299).contains(resp.statusCode),
                          let json = try? JSONValue.parse(data: resp.body, rejectTier1Keys: true),
                          let obj = json.objectValue,
                          let sha = (obj["sha256"]?.stringValue ?? obj["id"]?.stringValue),
                          !sha.isEmpty else {
                        return false
                    }
                    let mime = obj["mime_type"]?.stringValue ?? item.mimeType
                    let sizeBytes = obj["size_bytes"]?.safeInt64Value ?? Int64(item.data.count)
                    uploadedAttachments.append(.object([
                        "blob_id": .string(sha),
                        "filename": .string(item.filename),
                        "mime_type": .string(mime),
                        "size_bytes": .int(sizeBytes),
                    ]))
                } catch {
                    return false
                }
            }
        }

        let context = JSONValue.object([
            "source": .string("ios-companion"),
            "app_version": .string(appVersion),
        ])
        let trimmedBody = body.trimmingCharacters(in: .whitespacesAndNewlines)
        var text = "**Feedback: \(title)**"
        if !trimmedBody.isEmpty {
            text += "\n\n\(trimmedBody)"
        }
        var tags: [JSONValue] = [
            .string("feedback"),
            .string("status:open"),
            .string("feedback_record"),
        ]
        if !uploadedAttachments.isEmpty {
            tags.append(.string("has-attachments"))
        }

        let nodeBody = JSONValue.object([
            "title": .string(title),
            "body": .string(body),
            "text": .string(text),
            "status": .string("open"),
            "context": context,
            "attachments": .array(uploadedAttachments),
            "created_ms": .int(createdAtMs),
            "updated_ms": .int(createdAtMs),
        ])
        var putNode: [String: JSONValue] = [
            "id": .string("fb-\(clientOpId)"),
            "tags": .array(tags),
            "body": nodeBody,
        ]
        if let principal, !principal.isEmpty {
            putNode["owner"] = .string(principal)
        }
        let commitPayload = JSONValue.object([
            "client_op_id": .string(clientOpId),
            "preconditions": .array([]),
            "ops": .array([.object(["PutNode": .object(putNode)])]),
        ])
        guard let commitData = try? commitPayload.encodeData() else {
            return false
        }

        var commitHeaders = baseHeaders
        commitHeaders["Content-Type"] = "application/json"
        commitHeaders["Accept"] = "application/json"

        do {
            let response = try await transport.send(HTTPRequest(
                url: commitURL,
                method: .post,
                headers: commitHeaders,
                body: commitData,
                timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0
            ))
            guard (200...299).contains(response.statusCode),
                  response.statusCode != 202,
                  let obj = (try? JSONValue.parse(data: response.body, maxBytes: 64 * 1024, rejectTier1Keys: true))?.objectValue,
                  let headSeq = (obj["head_seq"]?.safeInt64Value ?? obj["seq"]?.safeInt64Value),
                  headSeq >= 0 else {
                return false
            }
            return true
        } catch {
            return false
        }
    }

    private func buildDirectStoreHeaders(
        accessToken: String,
        principal: String?,
        proxyHeaders: [String: String]
    ) -> [String: String] {
        var headers = PairingCredentials.sanitizeProxyHeaders(proxyHeaders)
        headers["Authorization"] = "Bearer \(accessToken)"
        headers[StoreHttpProtocol.protocolVersionHeader] = String(StoreHttpProtocol.protocolVersion)
        if let principal, !principal.isEmpty {
            headers[StoreHttpProtocol.principalHeader] = principal
        }
        return headers
    }

    /// Maps `POST /api/auth/pair/exchange` HTTP errors to canonical `PairErrorCode`s
    /// (aligned with `clients/web/src/device_auth.rs` and Zone A's `classifyPairHttpError`).
    public static func classifyPairHTTPError(status: Int, body: Data) -> PairErrorCode {
        if status == 429 { return .rateLimited }
        if let json = try? JSONValue.parse(data: body, rejectTier1Keys: false),
           let obj = json.objectValue {
            if let rawCode = obj["code"]?.stringValue,
               let parsed = PairErrorCode(rawValue: rawCode) {
                return parsed
            }
            let msg = (obj["error"]?.stringValue ?? obj["message"]?.stringValue ?? "").lowercased()
            if msg.contains("burned") || msg.contains("too many failed attempts") || msg.contains("already used") {
                return .codeBurned
            }
            if msg.contains("expired") && !msg.contains("invalid or expired") {
                return .codeExpired
            }
            if msg.contains("rate limit") || msg.contains("rate_limit") || msg.contains("too many requests") {
                return .rateLimited
            }
            if msg.contains("identity") || msg.contains("instance_id mismatch") {
                return .identityMismatch
            }
        }
        if status == 410 { return .codeExpired }
        if [400, 401, 403, 404, 409].contains(status) { return .codeInvalid }
        return .networkError
    }

    /// Distinguishes recoverable `401` refresh expiry from confirmed remote device revocation.
    /// Matches `clients/web/src/device_auth.rs`: `"refresh token expired"` maps to `.expired`, while
    /// explicit revocation codes/messages and Impromptu's `{"ok":false,"error":"invalid refresh token"}`
    /// (emitted on revoked/replayed/invalidated device tokens) map to `.revoked`. Generic/proxy
    /// `401` responses default conservatively to `.expired` so unsent IDB outbox data is preserved.
    public static func classifyRefreshUnauthorized(body: Data) -> AuthError {
        if let json = try? JSONValue.parse(data: body, rejectTier1Keys: false),
           let obj = json.objectValue {
            let code = (obj["code"]?.stringValue ?? "").lowercased()
            if code == "device_revoked" || code == "revoked" || code == "token_revoked" {
                return .revoked(message: "Device was revoked by the server.")
            }
            if code == "refresh_expired" || code == "token_expired" || code == "expired" {
                return .expired(message: "Refresh token expired; re-pair required.")
            }
            let msg = (obj["error"]?.stringValue ?? obj["message"]?.stringValue ?? "")
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .lowercased()
            if msg.contains("revoked") && !msg.contains("or expired") {
                return .revoked(message: "Device was revoked by the server.")
            }
            if obj["ok"]?.boolValue == false && msg == "invalid refresh token" {
                return .revoked(message: "Device refresh token was revoked or invalidated.")
            }
            if msg.contains("expired") {
                return .expired(message: "Refresh token expired; re-pair required.")
            }
        }
        return .expired(message: "Session expired; re-pair required.")
    }

    private static func parseTokenPair(data: Data) -> TokenPairResponse? {
        guard let json = try? JSONValue.parse(data: data, rejectTier1Keys: false),
              let obj = json.objectValue,
              let deviceId = obj["device_id"]?.stringValue, !deviceId.isEmpty,
              let instanceId = obj["instance_id"]?.stringValue, Identifiers.isValidInstanceId(instanceId),
              let principal = obj["principal"]?.stringValue, !principal.isEmpty,
              let scopeItems = obj["scopes"]?.arrayValue,
              let accessToken = obj["access_token"]?.stringValue, !accessToken.isEmpty,
              let accessExpiresIn = obj["access_expires_in"]?.safeInt64Value, accessExpiresIn > 0,
              let refreshToken = obj["refresh_token"]?.stringValue, !refreshToken.isEmpty,
              let refreshExpiresIn = obj["refresh_expires_in"]?.safeInt64Value, refreshExpiresIn > 0 else {
            return nil
        }
        var scopes: [String] = []
        for item in scopeItems {
            guard let s = item.stringValue else { return nil }
            scopes.append(s)
        }
        return TokenPairResponse(
            deviceId: deviceId,
            instanceId: instanceId,
            principal: principal,
            scopes: scopes,
            accessToken: accessToken,
            accessExpiresIn: accessExpiresIn,
            refreshToken: refreshToken,
            refreshExpiresIn: refreshExpiresIn
        )
    }

    private static func isHTMLResponse(_ response: HTTPResponse) -> Bool {
        if let ct = response.header("content-type")?.lowercased(),
           ct.contains("text/html") || ct.contains("application/xhtml+xml") {
            return true
        }
        let prefix = String(decoding: response.body.prefix(256), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        return prefix.hasPrefix("<!doctype html") || prefix.hasPrefix("<html")
    }
}

func saturatingAddMs(_ nowMs: Int64, seconds: Int64) -> Int64 {
    let clampedSeconds = max(0, seconds)
    let (delta, mulOverflow) = clampedSeconds.multipliedReportingOverflow(by: 1_000)
    if mulOverflow { return ImpromptuConstants.maxSafeJSInteger }
    let (sum, addOverflow) = nowMs.addingReportingOverflow(delta)
    if addOverflow { return ImpromptuConstants.maxSafeJSInteger }
    return min(sum, ImpromptuConstants.maxSafeJSInteger)
}
