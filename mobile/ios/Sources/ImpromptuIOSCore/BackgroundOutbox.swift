import Foundation

/// Action reversibility class for outbox handoffs. `oneWay` entries are probe-only and never replayed.
public enum BackgroundOutboxDoor: String, Codable, Equatable, Sendable {
    case twoWay = "two-way"
    case oneWay = "one-way"
}

/// Payload carried by a `client_op_id`-keyed background outbox handoff.
public enum BackgroundOutboxPayload: Equatable, Sendable {
    /// Metadata-only hint matching `PlatformAdapter` `BackgroundOutboxHint` (probed via `/api/ops/{id}`).
    case hint
    /// Idempotent `POST /api/commit` body preserving `client_op_id` and `Idempotency-Key`.
    case commit(preconditions: [JSONValue], ops: [JSONValue])
    /// Content-addressed `POST /api/blobs` upload body.
    case blob(data: Data, mimeType: String, filename: String?, blobId: String?)
}

/// Validated outbox item handed off from Zone B on enqueue or `onPause`.
public struct BackgroundOutboxHandoff: Equatable, Sendable {
    private static let forbiddenCrossInstanceKeys: Set<String> = [
        "pairing_id", "pairingId", "instance_id", "instanceId",
    ]

    public let clientOpId: String
    public let storeId: String
    public let door: BackgroundOutboxDoor
    public let kind: String
    public let createdAtMs: Int64
    public let needsProbe: Bool
    public let payload: BackgroundOutboxPayload

    public init(
        clientOpId: String,
        storeId: String,
        door: BackgroundOutboxDoor,
        kind: String,
        createdAtMs: Int64,
        needsProbe: Bool = false,
        payload: BackgroundOutboxPayload = .hint
    ) throws {
        guard Self.isValidClientOpId(clientOpId) else {
            throw BridgeError.invalidArguments("invalid outbox clientOpId")
        }
        let cleanStore = storeId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanStore.isEmpty, cleanStore.utf8.count <= 128, Identifiers.isValidRouteToken(cleanStore) else {
            throw BridgeError.invalidArguments("invalid outbox storeId")
        }
        guard (1...64).contains(kind.count), kind.utf8.count <= 256 else {
            throw BridgeError.invalidArguments("invalid outbox kind")
        }
        guard createdAtMs >= 0, createdAtMs <= ImpromptuConstants.maxSafeJSInteger else {
            throw BridgeError.invalidArguments("invalid outbox createdAt")
        }
        if case let .blob(data, mimeType, filename, blobId) = payload {
            guard !data.isEmpty, data.count <= ImpromptuConstants.maxOutboxPayloadBytes else {
                throw BridgeError.invalidArguments("invalid outbox blob size")
            }
            guard Self.isValidMimeType(mimeType) else {
                throw BridgeError.invalidArguments("invalid outbox blob mimeType")
            }
            if let filename, (filename.isEmpty || filename.count > 255 || filename.contains("/") || filename.contains("\\")) {
                throw BridgeError.invalidArguments("invalid outbox blob filename")
            }
            if let blobId, !Self.isValidBlobId(blobId) {
                throw BridgeError.invalidArguments("invalid outbox blobId")
            }
        }
        self.clientOpId = clientOpId
        self.storeId = cleanStore
        self.door = door
        self.kind = kind
        self.createdAtMs = createdAtMs
        self.needsProbe = needsProbe
        self.payload = payload
    }

    public static func isValidClientOpId(_ raw: String) -> Bool {
        raw != "." && raw != ".." && PushCrypto.isValidOpaqueId(raw, maxBytes: 128)
    }

    public static func isValidBlobId(_ raw: String) -> Bool {
        raw != "." && raw != ".." && PushCrypto.isValidOpaqueId(raw, maxBytes: ImpromptuConstants.maxOutboxBlobIdBytes)
    }

    public static func fromBridgeJSON(_ value: JSONValue) throws -> BackgroundOutboxHandoff {
        guard let obj = value.objectValue else {
            throw BridgeError.invalidArguments("outbox item must be an object")
        }
        for key in obj.keys where forbiddenCrossInstanceKeys.contains(key) {
            throw BridgeError.crossInstanceHandleForbidden(key)
        }
        guard let clientOpId = obj["clientOpId"]?.stringValue,
              let storeId = obj["storeId"]?.stringValue,
              let rawDoor = obj["door"]?.stringValue,
              let door = BackgroundOutboxDoor(rawValue: rawDoor),
              let kind = obj["kind"]?.stringValue,
              let createdRaw = obj["createdAt"]?.finiteDoubleValue,
              createdRaw >= 0,
              createdRaw <= Double(ImpromptuConstants.maxSafeJSInteger) else {
            throw BridgeError.invalidArguments("outbox item missing required fields")
        }
        let needsProbe = obj["needsProbe"]?.boolValue == true
        let payload: BackgroundOutboxPayload
        if let ops = obj["ops"]?.arrayValue {
            let pre = obj["preconditions"]?.arrayValue ?? []
            payload = .commit(preconditions: pre, ops: ops)
        } else if let blobB64 = obj["blobBase64"]?.stringValue {
            guard let data = Data(base64Encoded: blobB64) else {
                throw BridgeError.invalidArguments("outbox blobBase64 is invalid")
            }
            let mime = obj["mimeType"]?.stringValue ?? "application/octet-stream"
            let filename = obj["filename"]?.stringValue
            let blobId = obj["blobId"]?.stringValue
            payload = .blob(data: data, mimeType: mime, filename: filename, blobId: blobId)
        } else {
            payload = .hint
        }
        return try BackgroundOutboxHandoff(
            clientOpId: clientOpId,
            storeId: storeId,
            door: door,
            kind: kind,
            createdAtMs: Int64(createdRaw.rounded(.towardZero)),
            needsProbe: needsProbe,
            payload: payload
        )
    }

    private static func isValidMimeType(_ raw: String) -> Bool {
        guard (3...128).contains(raw.utf8.count), raw.contains("/") else { return false }
        return raw.utf8.allSatisfy { b in
            (0x30...0x39).contains(b)
                || (0x41...0x5A).contains(b)
                || (0x61...0x7A).contains(b)
                || b == 0x2F || b == 0x2D || b == 0x2B || b == 0x2E
        }
    }
}

/// Terminal outcome recorded for a settled background outbox operation.
public enum BackgroundOutboxReceiptStatus: String, Codable, Equatable, Sendable {
    case acked
    case conflict
    case failed
    case unknown
    case notFound = "not_found"
}

/// Receipt returned to Zone B on resume (`onOutboxReceipts` / `drainOutboxReceipts`).
public struct BackgroundOutboxReceipt: Codable, Equatable, Sendable {
    public let clientOpId: String
    public let storeId: String
    public let kind: String
    public let status: BackgroundOutboxReceiptStatus
    public let deduped: Bool
    public let seq: Int64?
    public let blobId: String?
    public let httpStatus: Int?
    public let settledAtMs: Int64

    public func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "clientOpId": .string(clientOpId),
            "storeId": .string(storeId),
            "kind": .string(kind),
            "status": .string(status.rawValue),
            "deduped": .bool(deduped),
            "settledAtMs": .int(settledAtMs),
        ]
        if let seq { obj["seq"] = .int(seq) }
        if let blobId { obj["blobId"] = .string(blobId) }
        if let httpStatus { obj["httpStatus"] = .int(Int64(httpStatus)) }
        return .object(obj)
    }
}

/// File-backed upload dispatched on a per-`pairing_id` background `URLSession`.
public struct BackgroundUploadRequest: Equatable, Sendable {
    public let pairingId: String
    public let sessionIdentifier: String
    public let clientOpId: String
    public let url: URL
    public let headers: [String: String]
    public let fileURL: URL
    public let timeoutSeconds: TimeInterval
}

public enum BackgroundUploadResult: Equatable, Sendable {
    case completed(HTTPResponse)
    case deferredToSystem
    case interrupted(String)
}

/// Summary of a `BackgroundOutboxEngine.handoff` batch.
public struct BackgroundOutboxHandoffResult: Equatable, Sendable {
    public let inserted: Int
    public let upgraded: Int
    public let skipped: Int

    public var shouldFlush: Bool { inserted > 0 || upgraded > 0 }
    public var acceptedAll: Bool { skipped == 0 }
}

/// Abstraction over per-`pairing_id` `URLSessionConfiguration.background(withIdentifier:)` uploads.
public protocol BackgroundUploadDispatching: Sendable {
    func enqueueUpload(_ request: BackgroundUploadRequest) async throws -> BackgroundUploadResult
    func cancelAll(pairingId: String, sessionIdentifier: String, reattachIfNeeded: Bool) async
}

/// Idempotent, per-`pairing_id` background outbox engine preserving `client_op_id`
/// across screen lock, probing `/api/ops/{client_op_id}` on ambiguous interruption,
/// refreshing Bearer tokens on `401`, and wiping cleanly on disconnect/revoke.
public actor BackgroundOutboxEngine {
    private enum PayloadKind: String, Codable {
        case hint
        case commit
        case blob
    }

    private enum EntryStatus: String, Codable {
        case queued
        case inflight
    }

    private struct StoredEntry: Codable {
        let clientOpId: String
        let storeId: String
        let door: BackgroundOutboxDoor
        let kind: String
        let createdAtMs: Int64
        var payloadKind: PayloadKind
        var payloadFile: String?
        var payloadBytes: Int
        var mimeType: String?
        var filename: String?
        var blobId: String?
        var status: EntryStatus
        var attempts: Int
        var needsProbe: Bool
        var lastAttemptAtMs: Int64?
        var instanceId: String?
        var principalHash: String?
    }

    private struct StoredState: Codable {
        var pending: [StoredEntry] = []
        var undeliveredReceipts: [BackgroundOutboxReceipt] = []
        var settledOpIds: [String] = []
        var settledOpStores: [String: String]?
    }

    private enum ProbeDecision {
        case settled(BackgroundOutboxReceipt)
        case stillPending
        case notFound
        case abortFlush
    }

    private static let sessionPrefixSegment = ".bg-outbox."
    /// `probeOp` response cap: `64 KiB` (`OP_DEDUPE_MAX_OUTCOME_BYTES`) plus `4 KiB`
    /// headroom for the outer `/api/ops/{client_op_id}` JSON status envelope.
    static let maxProbeResponseBytes = 64 * 1024 + 4 * 1024

    private let bundleIdentifier: String
    private let cache: AppGroupDeltaCache
    private let transport: HTTPTransport
    private let uploadDispatcher: BackgroundUploadDispatching
    private let tokenProvider: BearerTokenProviding
    private let nowMs: @Sendable () -> Int64
    private var generations: [String: UInt64] = [:]
    private var flushing = Set<String>()
    private var needsReflush = Set<String>()

    public init(
        bundleIdentifier: String = ImpromptuConstants.defaultBundleIdentifier,
        cache: AppGroupDeltaCache,
        transport: HTTPTransport,
        uploadDispatcher: BackgroundUploadDispatching,
        tokenProvider: BearerTokenProviding,
        nowMs: @escaping @Sendable () -> Int64 = { EpochClock.nowMs() }
    ) {
        self.bundleIdentifier = bundleIdentifier
        self.cache = cache
        self.transport = transport
        self.uploadDispatcher = uploadDispatcher
        self.tokenProvider = tokenProvider
        self.nowMs = nowMs
    }

    public static func sessionIdentifier(bundleIdentifier: String, pairingId: String) throws -> String {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw BackgroundCacheError.invalidPairingId(pairingId)
        }
        return "\(bundleIdentifier)\(sessionPrefixSegment)\(parsed.canonical)"
    }

    public static func pairingId(fromSessionIdentifier identifier: String, bundleIdentifier: String) -> String? {
        let prefix = "\(bundleIdentifier)\(sessionPrefixSegment)"
        guard identifier.hasPrefix(prefix) else { return nil }
        let suffix = String(identifier.dropFirst(prefix.count))
        return Identifiers.parsePairingId(suffix)?.canonical
    }

    /// Verifies that a background upload response stayed on the exact requested origin and path
    /// (iOS background `URLSession` always follows HTTP redirects automatically).
    public static func isSameUploadTarget(responseURL: URL?, originalRequestURL: URL?) -> Bool {
        guard let responseURL,
              let originalRequestURL,
              let responseOrigin = WebOrigin.from(url: responseURL),
              let originalOrigin = WebOrigin.from(url: originalRequestURL),
              responseOrigin == originalOrigin,
              let responsePath = URLComponents(url: responseURL, resolvingAgainstBaseURL: false)?.percentEncodedPath,
              let originalPath = URLComponents(url: originalRequestURL, resolvingAgainstBaseURL: false)?.percentEncodedPath else {
            return false
        }
        return responsePath == originalPath
    }

    /// Verifies that a TLS server-trust challenge matches the pairing's expected HTTPS origin.
    public static func matchesServerTrustOrigin(host: String, port: Int, expectedOrigin: WebOrigin?) -> Bool {
        guard let expectedOrigin, expectedOrigin.scheme == "https" else { return false }
        let candidate = WebOrigin(scheme: "https", host: host, port: port > 0 ? port : nil)
        return candidate == expectedOrigin
    }

    /// Splits receipts into FIFO chunks whose encoded JSON (plus `wrapperOverheadBytes` for the
    /// enclosing array/object) stays within `maxBytes`.
    public static func chunkReceipts(
        _ receipts: [BackgroundOutboxReceipt],
        maxBytes: Int = ImpromptuConstants.maxEnvelopeBytes,
        wrapperOverheadBytes: Int = 32
    ) -> [[BackgroundOutboxReceipt]] {
        guard !receipts.isEmpty, maxBytes > wrapperOverheadBytes else { return [] }
        var chunks: [[BackgroundOutboxReceipt]] = []
        var current: [BackgroundOutboxReceipt] = []
        var used = wrapperOverheadBytes
        for receipt in receipts {
            guard let size = try? receipt.toJSONValue().encodeData().count else { break }
            let sep = current.isEmpty ? 0 : 1
            if used + sep + size <= maxBytes {
                current.append(receipt)
                used += sep + size
            } else {
                if !current.isEmpty {
                    chunks.append(current)
                    current = []
                    used = wrapperOverheadBytes
                }
                guard wrapperOverheadBytes + size <= maxBytes else { break }
                current.append(receipt)
                used = wrapperOverheadBytes + size
            }
        }
        if !current.isEmpty {
            chunks.append(current)
        }
        return chunks
    }

    /// Persists new `client_op_id`-keyed items, deduplicating against pending and settled ops.
    public func handoff(
        pairingId: String,
        items: [BackgroundOutboxHandoff],
        instanceId: String? = nil,
        principalHash: String? = nil
    ) throws -> BackgroundOutboxHandoffResult {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw BackgroundCacheError.invalidPairingId(pairingId)
        }
        let canonical = parsed.canonical
        guard !items.isEmpty else {
            return BackgroundOutboxHandoffResult(inserted: 0, upgraded: 0, skipped: 0)
        }
        let result = try cache.withPairingLock(canonical) {
            let dir = try cache.outboxDirectory(for: canonical)
            let payloadsDir = dir.appendingPathComponent("payloads", isDirectory: true)
            let stateURL = dir.appendingPathComponent("state.json")
            var state = (try? cache.loadCodable(StoredState.self, at: stateURL, maxBytes: 512 * 1024)) ?? StoredState()
            let settledSet = Set(state.settledOpIds)
            var totalBytes = state.pending.reduce(0) { $0 + $1.payloadBytes }
            var inserted = 0
            var upgraded = 0
            var skipped = max(0, items.count - ImpromptuConstants.maxOutboxItems)
            var mutated = false

            for item in items.prefix(ImpromptuConstants.maxOutboxItems) {
                if settledSet.contains(item.clientOpId) { continue }
                if let idx = state.pending.firstIndex(where: { $0.clientOpId == item.clientOpId }) {
                    // Upgrade a queued metadata-only hint when a full payload arrives before flush.
                    if state.pending[idx].status == .queued,
                       state.pending[idx].payloadKind == .hint,
                       item.door != .oneWay,
                       item.payload != .hint {
                        guard Self.matchesIdentity(state.pending[idx], instanceId: instanceId, principalHash: principalHash),
                              let written = try writePayload(item, in: payloadsDir, currentTotalBytes: totalBytes) else {
                            skipped += 1
                            continue
                        }
                        state.pending[idx].payloadKind = written.kind
                        state.pending[idx].payloadFile = written.file
                        state.pending[idx].payloadBytes = written.bytes
                        state.pending[idx].mimeType = written.mimeType
                        state.pending[idx].filename = written.filename
                        state.pending[idx].blobId = written.blobId
                        totalBytes += written.bytes
                        upgraded += 1
                        mutated = true
                    }
                    continue
                }
                guard state.pending.count < ImpromptuConstants.maxOutboxItems else {
                    skipped += 1
                    continue
                }
                guard let written = try writePayload(item, in: payloadsDir, currentTotalBytes: totalBytes) else {
                    skipped += 1
                    continue
                }
                state.pending.append(StoredEntry(
                    clientOpId: item.clientOpId,
                    storeId: item.storeId,
                    door: item.door,
                    kind: item.kind,
                    createdAtMs: item.createdAtMs,
                    payloadKind: written.kind,
                    payloadFile: written.file,
                    payloadBytes: written.bytes,
                    mimeType: written.mimeType,
                    filename: written.filename,
                    blobId: written.blobId,
                    status: .queued,
                    attempts: 0,
                    needsProbe: item.needsProbe,
                    lastAttemptAtMs: nil,
                    instanceId: instanceId,
                    principalHash: principalHash
                ))
                totalBytes += written.bytes
                inserted += 1
                mutated = true
            }
            if mutated {
                try cache.saveCodable(state, at: stateURL)
            }
            return BackgroundOutboxHandoffResult(inserted: inserted, upgraded: upgraded, skipped: skipped)
        }
        if result.shouldFlush && flushing.contains(canonical) {
            needsReflush.insert(canonical)
        }
        return result
    }

    public func pendingCount(pairingId: String) -> Int {
        guard let parsed = Identifiers.parsePairingId(pairingId) else { return 0 }
        return (try? cache.withPairingLock(parsed.canonical) {
            let url = try cache.outboxDirectory(for: parsed.canonical).appendingPathComponent("state.json")
            return (try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024))?.pending.count ?? 0
        }) ?? 0
    }

    public func peekReceipts(pairingId: String) throws -> [BackgroundOutboxReceipt] {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw BackgroundCacheError.invalidPairingId(pairingId)
        }
        return try cache.withPairingLock(parsed.canonical) {
            let url = try cache.outboxDirectory(for: parsed.canonical).appendingPathComponent("state.json")
            return (try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024))?.undeliveredReceipts ?? []
        }
    }

    public func hasPersistedInFlightSession(pairingId: String) -> Bool {
        guard let parsed = Identifiers.parsePairingId(pairingId) else { return false }
        let canonical = parsed.canonical
        return cache.hasActiveBackgroundSession(forPairingId: canonical)
            || loadPending(canonical: canonical).contains(where: { $0.status == .inflight })
    }

    public func drainReceipts(
        pairingId: String,
        maxReplyBytes: Int = ImpromptuConstants.maxEnvelopeBytes
    ) throws -> [BackgroundOutboxReceipt] {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw BackgroundCacheError.invalidPairingId(pairingId)
        }
        let canonical = parsed.canonical
        return try cache.withPairingLock(canonical) {
            let url = try cache.outboxDirectory(for: canonical).appendingPathComponent("state.json")
            guard var state = try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024),
                  !state.undeliveredReceipts.isEmpty else {
                return []
            }
            guard let page = Self.chunkReceipts(state.undeliveredReceipts, maxBytes: maxReplyBytes).first,
                  !page.isEmpty else {
                return []
            }
            state.undeliveredReceipts.removeFirst(page.count)
            try cache.saveCodable(state, at: url)
            return page
        }
    }

    private static func normalizeAPIPrefix(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"),
              let norm = try? NormalizedServerURL.normalizeBasePath(trimmed),
              !norm.isEmpty else {
            return "/api"
        }
        return norm
    }

    /// Flushes pending items for one pairing in FIFO order using its isolated background session.
    public func flush(
        pairingId: String,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String,
        apiPrefix: String = "/api"
    ) async -> [BackgroundOutboxReceipt] {
        let resolvedPrefix = Self.normalizeAPIPrefix(apiPrefix)
        let isDirectStore = resolvedPrefix != "/api"
        guard let parsed = Identifiers.parsePairingId(pairingId),
              let sessionId = try? Self.sessionIdentifier(bundleIdentifier: bundleIdentifier, pairingId: parsed.canonical) else {
            return []
        }
        let canonical = parsed.canonical
        guard !flushing.contains(canonical) else {
            needsReflush.insert(canonical)
            return []
        }
        flushing.insert(canonical)
        defer {
            flushing.remove(canonical)
            needsReflush.remove(canonical)
        }
        let gen = generations[canonical, default: 0]

        guard !loadPending(canonical: canonical).isEmpty else { return [] }

        var creds: PairingCredentials
        do {
            creds = try await tokenProvider.validCredentials(
                pairingId: canonical,
                serverURL: serverURL,
                expectedInstanceId: expectedInstanceId,
                forceRefresh: false
            )
        } catch {
            return []
        }

        var settled: [BackgroundOutboxReceipt] = []
        var processedKeys = Set<String>()
        var stopFlush = false
        while !stopFlush && generations[canonical, default: 0] == gen && !Task.isCancelled {
            needsReflush.remove(canonical)
            let snapshot = loadPending(canonical: canonical)
            for entry in snapshot {
                guard generations[canonical, default: 0] == gen, !Task.isCancelled else {
                    stopFlush = true
                    break
                }
                let entryKey = "\(entry.clientOpId):\(entry.payloadKind.rawValue)"
                guard processedKeys.insert(entryKey).inserted else { continue }
                guard isPending(canonical: canonical, clientOpId: entry.clientOpId, storeId: entry.storeId) else {
                    continue
                }
                let currentPH = PrincipalHash.compute(creds.principal)
                guard Self.matchesIdentity(entry, instanceId: expectedInstanceId, principalHash: currentPH) else {
                    dropEntry(canonical: canonical, clientOpId: entry.clientOpId)
                    continue
                }

            // Fail closed if a Direct-Store entry targets a store outside the paired endpoint:
            // never forward `PairingCredentials` to a sibling `/stores/<other>` upstream and never
            // commit into the wrong store (per-store tokens belong in `StoreConnectionPool`).
            if isDirectStore && !StoreHttpProtocol.acceptsOutboxStoreId(entry.storeId, forDirectStoreApiPrefix: resolvedPrefix) {
                let receipt = makeReceipt(entry: entry, status: .failed, deduped: false, seq: nil, blobId: nil, httpStatus: nil)
                if persistSettlement(
                    canonical: canonical,
                    receipt: receipt,
                    recordDedupId: false,
                    expectedPayloadKind: entry.payloadKind
                ) {
                    settled.append(receipt)
                }
                continue
            }

            // One-way operations and metadata-only hints are strictly probe-only (never replayed).
            if entry.door == .oneWay || entry.payloadKind == .hint {
                let (decision, updatedCreds) = await probeOp(
                    entry: entry,
                    canonical: canonical,
                    serverURL: serverURL,
                    expectedInstanceId: expectedInstanceId,
                    apiPrefix: resolvedPrefix,
                    creds: creds
                )
                creds = updatedCreds
                guard generations[canonical, default: 0] == gen else { break }
                guard isPending(canonical: canonical, clientOpId: entry.clientOpId, storeId: entry.storeId) else {
                    continue
                }
                switch decision {
                case let .settled(receipt):
                    if persistSettlement(canonical: canonical, receipt: receipt) { settled.append(receipt) }
                case .notFound:
                    let receipt = makeReceipt(entry: entry, status: .notFound, deduped: false, seq: nil, blobId: nil, httpStatus: 404)
                    if persistSettlement(
                        canonical: canonical,
                        receipt: receipt,
                        recordDedupId: false,
                        expectedPayloadKind: entry.payloadKind
                    ) {
                        settled.append(receipt)
                    }
                case .stillPending:
                    markQueuedNeedsProbe(canonical: canonical, clientOpId: entry.clientOpId)
                case .abortFlush:
                    return settled
                }
                continue
            }

            if entry.payloadKind == .commit && (entry.needsProbe || entry.status == .inflight || entry.attempts > 0) {
                let (decision, updatedCreds) = await probeOp(
                    entry: entry,
                    canonical: canonical,
                    serverURL: serverURL,
                    expectedInstanceId: expectedInstanceId,
                    apiPrefix: resolvedPrefix,
                    creds: creds
                )
                creds = updatedCreds
                guard generations[canonical, default: 0] == gen else { break }
                guard isPending(canonical: canonical, clientOpId: entry.clientOpId, storeId: entry.storeId) else {
                    continue
                }
                switch decision {
                case let .settled(receipt):
                    if persistSettlement(canonical: canonical, receipt: receipt) { settled.append(receipt) }
                    continue
                case .stillPending:
                    if entry.status != .inflight {
                        markQueuedNeedsProbe(canonical: canonical, clientOpId: entry.clientOpId)
                    }
                    continue
                case .notFound:
                    break
                case .abortFlush:
                    return settled
                }
            }

            guard isPending(canonical: canonical, clientOpId: entry.clientOpId, storeId: entry.storeId) else {
                continue
            }

            guard let fileURL = payloadFileURL(canonical: canonical, entry: entry),
                  let uploadURL = buildUploadURL(serverURL: serverURL, entry: entry, apiPrefix: resolvedPrefix) else {
                let receipt = makeReceipt(entry: entry, status: .failed, deduped: false, seq: nil, blobId: nil, httpStatus: nil)
                if persistSettlement(canonical: canonical, receipt: receipt) { settled.append(receipt) }
                continue
            }

            for attempt in 0..<2 {
                guard generations[canonical, default: 0] == gen else {
                    stopFlush = true
                    break
                }
                guard isPending(canonical: canonical, clientOpId: entry.clientOpId, storeId: entry.storeId) else {
                    break
                }
                guard markInFlight(canonical: canonical, clientOpId: entry.clientOpId) else {
                    stopFlush = true
                    break
                }
                var headers = PairingCredentials.sanitizeProxyHeaders(creds.proxyHeaders)
                headers["Authorization"] = "Bearer \(creds.accessToken)"
                headers["Idempotency-Key"] = entry.clientOpId
                headers["Accept"] = "application/json"
                headers["Content-Type"] = entry.payloadKind == .blob
                    ? (entry.mimeType ?? "application/octet-stream")
                    : "application/json"
                if isDirectStore {
                    headers[StoreHttpProtocol.protocolVersionHeader] = String(StoreHttpProtocol.protocolVersion)
                    if !creds.principal.isEmpty {
                        headers[StoreHttpProtocol.principalHeader] = creds.principal
                    }
                }

                let req = BackgroundUploadRequest(
                    pairingId: canonical,
                    sessionIdentifier: sessionId,
                    clientOpId: entry.clientOpId,
                    url: uploadURL,
                    headers: headers,
                    fileURL: fileURL,
                    timeoutSeconds: ImpromptuConstants.backgroundUploadTimeoutSeconds
                )
                let result: BackgroundUploadResult
                do {
                    result = try await uploadDispatcher.enqueueUpload(req)
                } catch {
                    result = .interrupted("dispatch error")
                }
                guard generations[canonical, default: 0] == gen else { return settled }

                switch result {
                case .deferredToSystem:
                    // Keep inflight; background URLSession will call recordBackgroundUploadCompletion.
                    stopFlush = entry.payloadKind == .commit
                    break
                case .interrupted:
                    markQueuedNeedsProbe(canonical: canonical, clientOpId: entry.clientOpId)
                    stopFlush = true
                    break
                case let .completed(resp):
                    if resp.statusCode == 401 && attempt == 0 {
                        do {
                            creds = try await tokenProvider.validCredentials(
                                pairingId: canonical,
                                serverURL: serverURL,
                                expectedInstanceId: expectedInstanceId,
                                forceRefresh: true
                            )
                        } catch {
                            guard generations[canonical, default: 0] == gen else { return settled }
                            markQueuedNeedsProbe(canonical: canonical, clientOpId: entry.clientOpId)
                            stopFlush = true
                            break
                        }
                        guard generations[canonical, default: 0] == gen else { return settled }
                        guard isPending(canonical: canonical, clientOpId: entry.clientOpId, storeId: entry.storeId) else {
                            break
                        }
                        if entry.payloadKind == .commit {
                            let (probe, nextCreds) = await probeOp(
                                entry: entry,
                                canonical: canonical,
                                serverURL: serverURL,
                                expectedInstanceId: expectedInstanceId,
                                apiPrefix: resolvedPrefix,
                                creds: creds
                            )
                            creds = nextCreds
                            guard generations[canonical, default: 0] == gen else { return settled }
                            switch probe {
                            case let .settled(receipt):
                                if persistSettlement(canonical: canonical, receipt: receipt) { settled.append(receipt) }
                                break
                            case .stillPending:
                                markQueuedNeedsProbe(canonical: canonical, clientOpId: entry.clientOpId)
                                break
                            case .abortFlush:
                                markQueuedNeedsProbe(canonical: canonical, clientOpId: entry.clientOpId)
                                stopFlush = true
                                break
                            case .notFound:
                                continue
                            }
                            break
                        }
                        continue
                    }
                    if let receipt = classifyUploadResponse(entry: entry, response: resp) {
                        if persistSettlement(canonical: canonical, receipt: receipt) { settled.append(receipt) }
                    } else {
                        markQueuedNeedsProbe(canonical: canonical, clientOpId: entry.clientOpId)
                        stopFlush = true
                    }
                }
                break
            }
                if stopFlush { break }
            }
            guard !stopFlush, needsReflush.contains(canonical) else { break }
        }
        return settled
    }

    /// Settles (or marks for `/api/ops/{client_op_id}` probe) a task finished by a background `URLSession`.
    @discardableResult
    public func recordBackgroundUploadCompletion(
        pairingId: String,
        clientOpId: String,
        response: HTTPResponse?,
        errorDescription: String?
    ) -> BackgroundOutboxReceipt? {
        guard let parsed = Identifiers.parsePairingId(pairingId),
              BackgroundOutboxHandoff.isValidClientOpId(clientOpId) else {
            return nil
        }
        let canonical = parsed.canonical
        guard let entry = loadPending(canonical: canonical).first(where: { $0.clientOpId == clientOpId }) else {
            return nil
        }
        guard errorDescription == nil,
              let response,
              let receipt = classifyUploadResponse(entry: entry, response: response) else {
            markQueuedNeedsProbe(canonical: canonical, clientOpId: clientOpId)
            return nil
        }
        return persistSettlement(canonical: canonical, receipt: receipt) ? receipt : nil
    }

    /// Cancels in-flight background `URLSession` uploads (including deferred uploads after cold
    /// relaunch) while retaining queued outbox payloads across online auth expiry.
    public func cancelInFlight(pairingId: String) async {
        guard let parsed = Identifiers.parsePairingId(pairingId),
              let sessionId = try? Self.sessionIdentifier(bundleIdentifier: bundleIdentifier, pairingId: parsed.canonical) else {
            return
        }
        let canonical = parsed.canonical
        generations[canonical, default: 0] &+= 1
        let gen = generations[canonical, default: 0]
        let reattach = hasPersistedInFlightSession(pairingId: canonical)
        try? cache.withPairingLock(canonical) {
            let url = try cache.outboxDirectory(for: canonical).appendingPathComponent("state.json")
            guard var state = try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024) else {
                return
            }
            var changed = false
            for idx in state.pending.indices where state.pending[idx].status == .inflight {
                state.pending[idx].status = .queued
                state.pending[idx].needsProbe = true
                changed = true
            }
            if changed {
                try cache.saveCodable(state, at: url)
            }
        }
        await uploadDispatcher.cancelAll(pairingId: canonical, sessionIdentifier: sessionId, reattachIfNeeded: reattach)
        if generations[canonical, default: 0] == gen,
           !loadPending(canonical: canonical).contains(where: { $0.status == .inflight }) {
            try? cache.setBackgroundSessionActive(false, forPairingId: canonical)
        }
    }

    /// Cancels the pairing's isolated background `URLSession` (re-attaching after cold relaunch
    /// when a deferred upload was persisted) and deletes all staged outbox files.
    public func wipe(pairingId: String) async {
        guard let parsed = Identifiers.parsePairingId(pairingId),
              let sessionId = try? Self.sessionIdentifier(bundleIdentifier: bundleIdentifier, pairingId: parsed.canonical) else {
            return
        }
        let canonical = parsed.canonical
        generations[canonical, default: 0] &+= 1
        let gen = generations[canonical, default: 0]
        let reattach = hasPersistedInFlightSession(pairingId: canonical)
        try? cache.withPairingLock(canonical) {
            let dir = try cache.outboxDirectory(for: canonical)
            if FileManager.default.fileExists(atPath: dir.path) {
                try FileManager.default.removeItem(at: dir)
            }
        }
        await uploadDispatcher.cancelAll(pairingId: canonical, sessionIdentifier: sessionId, reattachIfNeeded: reattach)
        if generations[canonical, default: 0] == gen,
           !loadPending(canonical: canonical).contains(where: { $0.status == .inflight }) {
            try? cache.setBackgroundSessionActive(false, forPairingId: canonical)
        }
    }

    /// Removes pending items, undelivered receipts, safe unshared payload files, and tracked
    /// settled operation IDs belonging to a single revoked shared space (`storeId`).
    /// Never wipes `default`, `personal`, `all`, sibling spaces, or sibling pairings.
    public func wipe(pairingId: String, storeId: String) async {
        guard Identifiers.isValidSpaceId(storeId),
              storeId != "default",
              storeId != "personal",
              let parsed = Identifiers.parsePairingId(pairingId),
              let sessionId = try? Self.sessionIdentifier(bundleIdentifier: bundleIdentifier, pairingId: parsed.canonical) else {
            return
        }
        let canonical = parsed.canonical
        guard let dir = try? cache.outboxDirectory(for: canonical) else { return }
        let stateURL = dir.appendingPathComponent("state.json")
        guard FileManager.default.fileExists(atPath: stateURL.path) else { return }

        let reattach = hasPersistedInFlightSession(pairingId: canonical)
        var removedInFlight = false
        var cancelGen: UInt64 = 0
        try? cache.withPairingLock(canonical) {
            let lockedDir = try cache.outboxDirectory(for: canonical)
            let url = lockedDir.appendingPathComponent("state.json")
            guard var state = try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024) else {
                return
            }

            var removedPending: [StoredEntry] = []
            var retainedPending: [StoredEntry] = []
            retainedPending.reserveCapacity(state.pending.count)
            for entry in state.pending {
                if entry.storeId.lowercased() == storeId {
                    removedPending.append(entry)
                } else {
                    retainedPending.append(entry)
                }
            }

            var removedReceipts: [BackgroundOutboxReceipt] = []
            var retainedReceipts: [BackgroundOutboxReceipt] = []
            retainedReceipts.reserveCapacity(state.undeliveredReceipts.count)
            for receipt in state.undeliveredReceipts {
                if receipt.storeId.lowercased() == storeId {
                    removedReceipts.append(receipt)
                } else {
                    retainedReceipts.append(receipt)
                }
            }

            var removedOpIds = Set<String>()
            for entry in removedPending { removedOpIds.insert(entry.clientOpId) }
            for receipt in removedReceipts { removedOpIds.insert(receipt.clientOpId) }
            var storesMap = state.settledOpStores
            var storesChanged = false
            if var map = storesMap {
                for (opId, mappedStore) in map where mappedStore.lowercased() == storeId {
                    removedOpIds.insert(opId)
                }
                for opId in removedOpIds where map.removeValue(forKey: opId) != nil {
                    storesChanged = true
                }
                storesMap = map.isEmpty ? nil : map
            }

            let priorSettledCount = state.settledOpIds.count
            let retainedSettledIds = removedOpIds.isEmpty
                ? state.settledOpIds
                : state.settledOpIds.filter { !removedOpIds.contains($0) }
            let settledChanged = retainedSettledIds.count != priorSettledCount

            guard !removedPending.isEmpty || !removedReceipts.isEmpty || settledChanged || storesChanged else {
                return
            }

            if removedPending.contains(where: { $0.status == .inflight }) {
                removedInFlight = true
                generations[canonical, default: 0] &+= 1
                cancelGen = generations[canonical, default: 0]
                for idx in retainedPending.indices where retainedPending[idx].status == .inflight {
                    retainedPending[idx].status = .queued
                    retainedPending[idx].needsProbe = true
                }
            }

            let retainedPayloadFiles = Set(retainedPending.compactMap(\.payloadFile))
            let payloadsDir = lockedDir.appendingPathComponent("payloads", isDirectory: true)
            let filesToRemove = removedPending.compactMap(\.payloadFile).filter {
                Self.isSafePayloadFileName($0) && !retainedPayloadFiles.contains($0)
            }
            for file in filesToRemove {
                try? FileManager.default.removeItem(at: payloadsDir.appendingPathComponent(file))
            }

            state.pending = retainedPending
            state.undeliveredReceipts = retainedReceipts
            state.settledOpIds = retainedSettledIds
            if storesChanged {
                state.settledOpStores = storesMap
            }
            try cache.saveCodable(state, at: url)
        }

        guard removedInFlight else { return }
        await uploadDispatcher.cancelAll(pairingId: canonical, sessionIdentifier: sessionId, reattachIfNeeded: reattach)
        if generations[canonical, default: 0] == cancelGen,
           !loadPending(canonical: canonical).contains(where: { $0.status == .inflight }) {
            try? cache.setBackgroundSessionActive(false, forPairingId: canonical)
        }
    }

    // MARK: - Private helpers

    private struct WrittenPayload {
        let kind: PayloadKind
        let file: String?
        let bytes: Int
        let mimeType: String?
        let filename: String?
        let blobId: String?
    }

    private func writePayload(
        _ item: BackgroundOutboxHandoff,
        in payloadsDir: URL,
        currentTotalBytes: Int
    ) throws -> WrittenPayload? {
        // Never persist a replayable payload for one-way ops.
        if item.door == .oneWay {
            return WrittenPayload(kind: .hint, file: nil, bytes: 0, mimeType: nil, filename: nil, blobId: nil)
        }
        switch item.payload {
        case .hint:
            return WrittenPayload(kind: .hint, file: nil, bytes: 0, mimeType: nil, filename: nil, blobId: nil)
        case let .commit(preconditions, ops):
            let body = try JSONValue.object([
                "client_op_id": .string(item.clientOpId),
                "preconditions": .array(preconditions),
                "ops": .array(ops),
            ]).encodeData()
            guard body.count <= ImpromptuConstants.maxOutboxPayloadBytes,
                  currentTotalBytes + body.count <= ImpromptuConstants.maxOutboxTotalBytes else { return nil }
            let name = "\(UUID().uuidString.lowercased()).json"
            try cache.atomicWrite(body, to: payloadsDir.appendingPathComponent(name))
            return WrittenPayload(kind: .commit, file: name, bytes: body.count, mimeType: "application/json", filename: nil, blobId: nil)
        case let .blob(data, mimeType, filename, blobId):
            guard data.count <= ImpromptuConstants.maxOutboxPayloadBytes,
                  currentTotalBytes + data.count <= ImpromptuConstants.maxOutboxTotalBytes else { return nil }
            let name = "\(UUID().uuidString.lowercased()).bin"
            try cache.atomicWrite(data, to: payloadsDir.appendingPathComponent(name))
            return WrittenPayload(kind: .blob, file: name, bytes: data.count, mimeType: mimeType, filename: filename, blobId: blobId)
        }
    }

    private func probeOp(
        entry: StoredEntry,
        canonical: String,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String,
        apiPrefix: String,
        creds initialCreds: PairingCredentials
    ) async -> (ProbeDecision, PairingCredentials) {
        let encodedId = entry.clientOpId.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? entry.clientOpId
        let isDirectStore = apiPrefix != "/api"
        if isDirectStore && !StoreHttpProtocol.acceptsOutboxStoreId(entry.storeId, forDirectStoreApiPrefix: apiPrefix) {
            let receipt = makeReceipt(entry: entry, status: .failed, deduped: false, seq: nil, blobId: nil, httpStatus: nil)
            return (.settled(receipt), initialCreds)
        }
        guard let base = serverURL.endpointURL("\(apiPrefix)/ops/\(encodedId)"),
              var comps = URLComponents(url: base, resolvingAgainstBaseURL: false) else {
            return (.abortFlush, initialCreds)
        }
        if !isDirectStore && entry.storeId != "default" {
            comps.queryItems = [URLQueryItem(name: "store_id", value: entry.storeId)]
        }
        guard let url = comps.url else { return (.abortFlush, initialCreds) }

        var creds = initialCreds
        for attempt in 0..<2 {
            var headers = PairingCredentials.sanitizeProxyHeaders(creds.proxyHeaders)
            headers["Authorization"] = "Bearer \(creds.accessToken)"
            headers["Accept"] = "application/json"
            if isDirectStore {
                headers[StoreHttpProtocol.protocolVersionHeader] = String(StoreHttpProtocol.protocolVersion)
                if !creds.principal.isEmpty {
                    headers[StoreHttpProtocol.principalHeader] = creds.principal
                }
            }
            guard let resp = try? await transport.send(HTTPRequest(
                url: url,
                method: .get,
                headers: headers,
                timeoutSeconds: ImpromptuConstants.backgroundDeltaTimeoutSeconds,
                maxResponseBytes: Self.maxProbeResponseBytes
            )) else {
                return (.abortFlush, creds)
            }
            if resp.statusCode == 401 && attempt == 0 {
                guard let refreshed = try? await tokenProvider.validCredentials(
                    pairingId: canonical,
                    serverURL: serverURL,
                    expectedInstanceId: expectedInstanceId,
                    forceRefresh: true
                ) else {
                    return (.abortFlush, creds)
                }
                creds = refreshed
                guard isPending(canonical: canonical, clientOpId: entry.clientOpId, storeId: entry.storeId) else {
                    return (.notFound, creds)
                }
                continue
            }
            if resp.statusCode == 404 {
                return (.notFound, creds)
            }
            guard resp.statusCode == 200 || resp.statusCode == 202 || resp.statusCode == 409 else {
                return (.abortFlush, creds)
            }
            guard let obj = (try? JSONValue.parse(
                data: resp.body,
                maxBytes: Self.maxProbeResponseBytes,
                rejectTier1Keys: true
            ))?.objectValue else {
                return (.abortFlush, creds)
            }
            let record = obj["record"]?.objectValue ?? obj
            guard let status = record["status"]?.stringValue else {
                return (.abortFlush, creds)
            }
            let seq = (record["result_seq"]?.safeInt64Value ?? record["seq"]?.safeInt64Value).flatMap { $0 >= 0 ? $0 : nil }
            switch status {
            case "committed":
                return (.settled(makeReceipt(entry: entry, status: .acked, deduped: true, seq: seq, blobId: nil, httpStatus: resp.statusCode)), creds)
            case "pending":
                return (.stillPending, creds)
            case "rejected":
                return (.settled(makeReceipt(entry: entry, status: .failed, deduped: false, seq: seq, blobId: nil, httpStatus: resp.statusCode)), creds)
            case "unknown":
                return (.settled(makeReceipt(entry: entry, status: .unknown, deduped: false, seq: seq, blobId: nil, httpStatus: resp.statusCode)), creds)
            default:
                return (.abortFlush, creds)
            }
        }
        return (.abortFlush, creds)
    }

    private func classifyUploadResponse(entry: StoredEntry, response: HTTPResponse) -> BackgroundOutboxReceipt? {
        let code = response.statusCode
        let obj = (try? JSONValue.parse(data: response.body, maxBytes: 64 * 1024, rejectTier1Keys: true))?.objectValue
        if (200...299).contains(code) && code != 202 {
            guard let obj else { return nil }
            switch entry.payloadKind {
            case .commit:
                guard let seq = (obj["head_seq"]?.safeInt64Value ?? obj["seq"]?.safeInt64Value),
                      seq >= 0 else {
                    return nil
                }
                let deduped = obj["deduped"]?.boolValue == true
                return makeReceipt(entry: entry, status: .acked, deduped: deduped, seq: seq, blobId: nil, httpStatus: code)
            case .blob:
                guard let blobId = (obj["id"]?.stringValue ?? obj["sha256"]?.stringValue),
                      BackgroundOutboxHandoff.isValidBlobId(blobId) else {
                    return nil
                }
                let deduped = obj["deduped"]?.boolValue == true || obj["created"]?.boolValue == false || code == 200
                return makeReceipt(entry: entry, status: .acked, deduped: deduped, seq: nil, blobId: blobId, httpStatus: code)
            case .hint:
                return nil
            }
        }
        if code == 409 {
            return makeReceipt(entry: entry, status: .conflict, deduped: false, seq: nil, blobId: nil, httpStatus: code)
        }
        if (400...499).contains(code) && code != 401 && code != 408 && code != 429 {
            return makeReceipt(entry: entry, status: .failed, deduped: false, seq: nil, blobId: nil, httpStatus: code)
        }
        return nil
    }

    private func buildUploadURL(serverURL: NormalizedServerURL, entry: StoredEntry, apiPrefix: String) -> URL? {
        let isDirectStore = apiPrefix != "/api"
        if isDirectStore && !StoreHttpProtocol.acceptsOutboxStoreId(entry.storeId, forDirectStoreApiPrefix: apiPrefix) {
            return nil
        }
        let path = entry.payloadKind == .blob ? "\(apiPrefix)/blobs" : "\(apiPrefix)/commit"
        guard let base = serverURL.endpointURL(path),
              var comps = URLComponents(url: base, resolvingAgainstBaseURL: false) else {
            return nil
        }
        var items: [URLQueryItem] = []
        if !isDirectStore && entry.storeId != "default" {
            items.append(URLQueryItem(name: "store_id", value: entry.storeId))
        }
        if entry.payloadKind == .blob, let filename = entry.filename {
            items.append(URLQueryItem(name: "filename", value: filename))
        }
        if !items.isEmpty { comps.queryItems = items }
        return comps.url
    }

    private static func isSafePayloadFileName(_ name: String) -> Bool {
        !name.isEmpty
            && name != "."
            && name != ".."
            && !name.contains("/")
            && !name.contains("\\")
    }

    private func payloadFileURL(canonical: String, entry: StoredEntry) -> URL? {
        guard let name = entry.payloadFile,
              Self.isSafePayloadFileName(name),
              let dir = try? cache.outboxDirectory(for: canonical) else {
            return nil
        }
        let url = dir.appendingPathComponent("payloads", isDirectory: true).appendingPathComponent(name)
        return FileManager.default.fileExists(atPath: url.path) ? url : nil
    }

    private func isPending(canonical: String, clientOpId: String, storeId: String) -> Bool {
        let targetStore = storeId.lowercased()
        return loadPending(canonical: canonical).contains {
            $0.clientOpId == clientOpId && $0.storeId.lowercased() == targetStore
        }
    }

    private func loadPending(canonical: String) -> [StoredEntry] {
        (try? cache.withPairingLock(canonical) {
            let url = try cache.outboxDirectory(for: canonical).appendingPathComponent("state.json")
            return (try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024))?.pending ?? []
        }) ?? []
    }

    private static func matchesIdentity(
        _ entry: StoredEntry,
        instanceId: String?,
        principalHash: String?
    ) -> Bool {
        if let storedInst = entry.instanceId, let instanceId, storedInst != instanceId {
            return false
        }
        if let storedPH = entry.principalHash, let principalHash, storedPH != principalHash {
            return false
        }
        return true
    }

    private func dropEntry(canonical: String, clientOpId: String) {
        let hasRemainingInFlight = try? cache.withPairingLock(canonical) { () -> Bool? in
            let dir = try cache.outboxDirectory(for: canonical)
            let url = dir.appendingPathComponent("state.json")
            guard var state = try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024),
                  let idx = state.pending.firstIndex(where: { $0.clientOpId == clientOpId }) else {
                return nil
            }
            let removed = state.pending.remove(at: idx)
            if let file = removed.payloadFile {
                let fileURL = dir.appendingPathComponent("payloads", isDirectory: true).appendingPathComponent(file)
                try? FileManager.default.removeItem(at: fileURL)
            }
            try cache.saveCodable(state, at: url)
            return removed.status == .inflight || state.pending.contains(where: { $0.status == .inflight })
        }
        if hasRemainingInFlight == false {
            try? cache.setBackgroundSessionActive(false, forPairingId: canonical)
        }
    }

    private func markInFlight(canonical: String, clientOpId: String) -> Bool {
        let marked = (try? cache.withPairingLock(canonical) {
            let url = try cache.outboxDirectory(for: canonical).appendingPathComponent("state.json")
            guard var state = try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024),
                  let idx = state.pending.firstIndex(where: { $0.clientOpId == clientOpId }) else {
                return false
            }
            state.pending[idx].status = .inflight
            state.pending[idx].attempts += 1
            state.pending[idx].needsProbe = true
            state.pending[idx].lastAttemptAtMs = nowMs()
            try cache.saveCodable(state, at: url)
            return true
        }) ?? false
        if marked {
            try? cache.setBackgroundSessionActive(true, forPairingId: canonical)
        }
        return marked
    }

    private func markQueuedNeedsProbe(canonical: String, clientOpId: String) {
        let hasRemainingInFlight = try? cache.withPairingLock(canonical) { () -> Bool? in
            let url = try cache.outboxDirectory(for: canonical).appendingPathComponent("state.json")
            guard var state = try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024),
                  let idx = state.pending.firstIndex(where: { $0.clientOpId == clientOpId }) else {
                return nil
            }
            state.pending[idx].status = .queued
            state.pending[idx].needsProbe = true
            try cache.saveCodable(state, at: url)
            return state.pending.contains(where: { $0.status == .inflight })
        }
        if hasRemainingInFlight == false {
            try? cache.setBackgroundSessionActive(false, forPairingId: canonical)
        }
    }

    private func persistSettlement(
        canonical: String,
        receipt: BackgroundOutboxReceipt,
        recordDedupId: Bool = true,
        expectedPayloadKind: PayloadKind? = nil
    ) -> Bool {
        let outcome = try? cache.withPairingLock(canonical) { () -> (Bool, Bool) in
            let dir = try cache.outboxDirectory(for: canonical)
            let url = dir.appendingPathComponent("state.json")
            guard var state = try? cache.loadCodable(StoredState.self, at: url, maxBytes: 512 * 1024),
                  let idx = state.pending.firstIndex(where: { $0.clientOpId == receipt.clientOpId }) else {
                return (false, true)
            }
            if let expectedPayloadKind, state.pending[idx].payloadKind != expectedPayloadKind {
                return (false, true)
            }
            if state.pending[idx].storeId.lowercased() != receipt.storeId.lowercased() {
                return (false, true)
            }
            let removed = state.pending.remove(at: idx)
            if let file = removed.payloadFile {
                let fileURL = dir.appendingPathComponent("payloads", isDirectory: true).appendingPathComponent(file)
                try? FileManager.default.removeItem(at: fileURL)
            }
            state.undeliveredReceipts.append(receipt)
            while state.undeliveredReceipts.count > ImpromptuConstants.maxOutboxReceipts {
                state.undeliveredReceipts.removeFirst()
            }
            if recordDedupId && !state.settledOpIds.contains(receipt.clientOpId) {
                state.settledOpIds.append(receipt.clientOpId)
                var stores = state.settledOpStores ?? [:]
                stores[receipt.clientOpId] = receipt.storeId.lowercased()
                while state.settledOpIds.count > ImpromptuConstants.maxOutboxReceipts {
                    let evicted = state.settledOpIds.removeFirst()
                    if !state.settledOpIds.contains(evicted) {
                        stores.removeValue(forKey: evicted)
                    }
                }
                state.settledOpStores = stores.isEmpty ? nil : stores
            }
            try cache.saveCodable(state, at: url)
            return (true, state.pending.contains(where: { $0.status == .inflight }))
        }
        if let outcome, outcome.0, !outcome.1 {
            try? cache.setBackgroundSessionActive(false, forPairingId: canonical)
        }
        return outcome?.0 ?? false
    }

    private func makeReceipt(
        entry: StoredEntry,
        status: BackgroundOutboxReceiptStatus,
        deduped: Bool,
        seq: Int64?,
        blobId: String?,
        httpStatus: Int?
    ) -> BackgroundOutboxReceipt {
        BackgroundOutboxReceipt(
            clientOpId: entry.clientOpId,
            storeId: entry.storeId,
            kind: entry.kind,
            status: status,
            deduped: deduped,
            seq: seq,
            blobId: blobId,
            httpStatus: httpStatus,
            settledAtMs: nowMs()
        )
    }
}
