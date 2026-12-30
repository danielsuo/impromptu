import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Errors produced when validating or persisting shared App Group background data.
public enum BackgroundCacheError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidPairingId(String)
    case invalidStoreId(String)
    case invalidDelta(String)
    case deltaTooLarge(Int)
    case identityMismatch
    case symlinkRejected
    case lockedBeforeFirstUnlock
    case ioFailure(String)

    public var description: String {
        switch self {
        case let .invalidPairingId(id): return "Invalid pairing_id '\(id)'."
        case let .invalidStoreId(id): return "Invalid store_id '\(id)'."
        case let .invalidDelta(reason): return "Invalid push delta: \(reason)."
        case let .deltaTooLarge(bytes): return "Push delta exceeds \(bytes) bytes."
        case .identityMismatch: return "Push delta identity does not match pairing."
        case .symlinkRejected: return "Refusing symlinked App Group cache path."
        case .lockedBeforeFirstUnlock: return "App Group storage is unavailable before first unlock."
        case let .ioFailure(msg): return "App Group cache I/O failed: \(msg)."
        }
    }

    static func classify(_ error: Error) -> BackgroundCacheError {
        if let existing = error as? BackgroundCacheError {
            return existing
        }
        let ns = error as NSError
        if (ns.domain == NSCocoaErrorDomain && (ns.code == NSFileReadNoPermissionError || ns.code == NSFileWriteNoPermissionError))
            || (ns.domain == NSPOSIXErrorDomain && (ns.code == Int(EPERM) || ns.code == Int(EACCES))) {
            return .lockedBeforeFirstUnlock
        }
        return .ioFailure(ns.localizedDescription)
    }
}

/// Non-secret per-`pairing_id` routing metadata shared with the NSE and background tasks.
public struct PairingBackgroundProfile: Codable, Equatable, Sendable {
    public let pairingId: String
    public let instanceId: String
    public var baseURL: String
    public var localLabel: String
    public var principalHash: String
    public var deviceId: String
    public var routeId: String?
    public var pushMode: PushMode?
    public var pushEnabled: Bool
    public var storeId: String
    public var storeApiPrefix: String?
    public var updatedAtMs: Int64

    public init(
        pairingId: String,
        instanceId: String,
        baseURL: String,
        localLabel: String,
        principalHash: String,
        deviceId: String,
        routeId: String? = nil,
        pushMode: PushMode? = nil,
        pushEnabled: Bool = false,
        storeId: String = "default",
        storeApiPrefix: String? = nil,
        updatedAtMs: Int64
    ) {
        self.pairingId = pairingId.lowercased()
        self.instanceId = instanceId
        self.baseURL = baseURL
        let trimmedLabel = localLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        self.localLabel = trimmedLabel.isEmpty ? "Impromptu" : String(trimmedLabel.prefix(ImpromptuConstants.maxAliasLength))
        self.principalHash = principalHash
        self.deviceId = deviceId
        self.routeId = routeId
        self.pushMode = pushMode
        self.pushEnabled = pushEnabled
        let trimmedStore = storeId.trimmingCharacters(in: .whitespacesAndNewlines)
        self.storeId = trimmedStore.isEmpty ? "default" : trimmedStore
        self.storeApiPrefix = storeApiPrefix
        self.updatedAtMs = updatedAtMs
    }
}

/// Viewer-scoped badge counts matching `clients/web/core/host/platform.ts` `BackgroundBadges`.
public struct BackgroundBadges: Equatable, Sendable {
    public let unread: Int
    public let mentions: Int
    public let waiting: Int
    public let decide: Int
    public let needsYou: Int?

    public init(unread: Int, mentions: Int, waiting: Int, decide: Int, needsYou: Int? = nil) {
        let cap = ImpromptuConstants.maxBadgeCount
        self.unread = min(max(unread, 0), cap)
        self.mentions = min(max(mentions, 0), cap)
        self.waiting = min(max(waiting, 0), cap)
        self.decide = min(max(decide, 0), cap)
        self.needsYou = needsYou.map { min(max($0, 0), cap) }
    }

    public var appBadge: Int {
        let attention = needsYou ?? max(waiting, decide)
        return min(ImpromptuConstants.maxBadgeCount, unread + attention)
    }

    public func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "unread": .int(Int64(unread)),
            "mentions": .int(Int64(mentions)),
            "waiting": .int(Int64(waiting)),
            "decide": .int(Int64(decide)),
        ]
        if let needsYou {
            obj["needsYou"] = .int(Int64(needsYou))
        }
        return .object(obj)
    }

    static func fromJSONValue(_ value: JSONValue?) -> BackgroundBadges {
        let obj = value?.objectValue ?? [:]
        func read(_ key: String) -> Int {
            guard let n = obj[key]?.safeInt64Value, n >= 0 else { return 0 }
            return Int(min(n, Int64(ImpromptuConstants.maxBadgeCount)))
        }
        let rawNY = obj["needsYou"]?.safeInt64Value ?? obj["needs_you"]?.safeInt64Value
        let ny = rawNY.flatMap { $0 >= 0 ? Int(min($0, Int64(ImpromptuConstants.maxBadgeCount))) : nil }
        return BackgroundBadges(
            unread: read("unread"),
            mentions: read("mentions"),
            waiting: read("waiting"),
            decide: read("decide"),
            needsYou: ny
        )
    }
}

/// Normalized staged `/api/push/delta` payload matching `PlatformAdapter` `StagedDeltaRecord`.
public struct StagedDeltaRecord: Equatable, Sendable {
    public let v: Int = 1
    public let instanceId: String
    public let principalHash: String
    public let storeId: String
    public let storeUid: String?
    public let schemaVersion: Int64?
    public let revEpoch: String?
    public let aclEpoch: Int64?
    public let viewerScope: String?
    public let sinceSeq: Int64
    public let headSeq: Int64
    public let eventsFloorSeq: Int64
    public let nextSince: Int64?
    public let hasMore: Bool
    public let truncated: Bool
    public let resyncRequired: Bool
    public let badges: BackgroundBadges
    public let messages: [JSONValue]
    public let threads: [JSONValue]
    public let inbox: [JSONValue]
    public let brief: [JSONValue]
    public let events: [JSONValue]
    public let stagedSyncJson: String?
    public let tsMs: Int64

    public init(
        instanceId: String,
        principalHash: String,
        storeId: String,
        storeUid: String? = nil,
        schemaVersion: Int64? = nil,
        revEpoch: String? = nil,
        aclEpoch: Int64? = nil,
        viewerScope: String? = nil,
        sinceSeq: Int64,
        headSeq: Int64,
        eventsFloorSeq: Int64,
        nextSince: Int64? = nil,
        hasMore: Bool = false,
        truncated: Bool = false,
        resyncRequired: Bool = false,
        badges: BackgroundBadges,
        messages: [JSONValue] = [],
        threads: [JSONValue] = [],
        inbox: [JSONValue] = [],
        brief: [JSONValue] = [],
        events: [JSONValue] = [],
        stagedSyncJson: String? = nil,
        tsMs: Int64
    ) {
        self.instanceId = instanceId
        self.principalHash = principalHash
        self.storeId = storeId
        self.storeUid = storeUid
        self.schemaVersion = schemaVersion
        self.revEpoch = revEpoch
        self.aclEpoch = aclEpoch
        self.viewerScope = viewerScope
        self.sinceSeq = sinceSeq
        self.headSeq = headSeq
        self.eventsFloorSeq = eventsFloorSeq
        self.nextSince = nextSince
        self.hasMore = hasMore
        self.truncated = truncated
        self.resyncRequired = resyncRequired
        self.badges = badges
        self.messages = messages
        self.threads = threads
        self.inbox = inbox
        self.brief = brief
        self.events = events
        self.stagedSyncJson = stagedSyncJson
        self.tsMs = tsMs
    }

    public var hasStagedSync: Bool {
        guard let stagedSyncJson else { return false }
        return !stagedSyncJson.isEmpty
    }

    public var isEmptyPayload: Bool {
        messages.isEmpty
            && threads.isEmpty
            && inbox.isEmpty
            && brief.isEmpty
            && events.isEmpty
            && !hasStagedSync
    }

    public func withoutStagedSync() -> StagedDeltaRecord {
        guard stagedSyncJson != nil else { return self }
        return StagedDeltaRecord(
            instanceId: instanceId,
            principalHash: principalHash,
            storeId: storeId,
            storeUid: storeUid,
            schemaVersion: schemaVersion,
            revEpoch: revEpoch,
            aclEpoch: aclEpoch,
            viewerScope: viewerScope,
            sinceSeq: sinceSeq,
            headSeq: headSeq,
            eventsFloorSeq: eventsFloorSeq,
            nextSince: nextSince,
            hasMore: hasMore,
            truncated: truncated,
            resyncRequired: resyncRequired,
            badges: badges,
            messages: messages,
            threads: threads,
            inbox: inbox,
            brief: brief,
            events: events,
            stagedSyncJson: nil,
            tsMs: tsMs
        )
    }

    public func withOptionBSync(
        headSeq: Int64? = nil,
        nextSince: Int64? = nil,
        hasMore: Bool? = nil,
        truncated: Bool? = nil,
        resyncRequired: Bool? = nil,
        revEpoch: String? = nil,
        aclEpoch: Int64? = nil,
        viewerScope: String? = nil,
        stagedSyncJson: String? = nil
    ) -> StagedDeltaRecord {
        let nextResync = resyncRequired ?? self.resyncRequired
        let nextHead = max(self.headSeq, headSeq ?? self.headSeq)
        let resolvedNextSince: Int64?
        if nextResync {
            resolvedNextSince = nextHead
        } else if let nextSince {
            resolvedNextSince = max(0, nextSince)
        } else {
            resolvedNextSince = self.nextSince
        }
        return StagedDeltaRecord(
            instanceId: instanceId,
            principalHash: principalHash,
            storeId: storeId,
            storeUid: storeUid,
            schemaVersion: schemaVersion,
            revEpoch: revEpoch ?? self.revEpoch,
            aclEpoch: aclEpoch ?? self.aclEpoch,
            viewerScope: viewerScope ?? self.viewerScope,
            sinceSeq: sinceSeq,
            headSeq: nextHead,
            eventsFloorSeq: eventsFloorSeq,
            nextSince: resolvedNextSince,
            hasMore: nextResync ? false : (hasMore ?? self.hasMore),
            truncated: nextResync ? false : (truncated ?? self.truncated),
            resyncRequired: nextResync,
            badges: badges,
            messages: messages,
            threads: threads,
            inbox: inbox,
            brief: brief,
            events: events,
            stagedSyncJson: nextResync ? nil : (stagedSyncJson ?? self.stagedSyncJson),
            tsMs: tsMs
        )
    }

    func withRefreshedBadges(_ badges: BackgroundBadges, tsMs: Int64) -> StagedDeltaRecord {
        StagedDeltaRecord(
            instanceId: instanceId,
            principalHash: principalHash,
            storeId: storeId,
            storeUid: storeUid,
            schemaVersion: schemaVersion,
            revEpoch: revEpoch,
            aclEpoch: aclEpoch,
            viewerScope: viewerScope,
            sinceSeq: sinceSeq,
            headSeq: headSeq,
            eventsFloorSeq: eventsFloorSeq,
            nextSince: nextSince,
            hasMore: hasMore,
            truncated: truncated,
            resyncRequired: resyncRequired,
            badges: badges,
            messages: messages,
            threads: threads,
            inbox: inbox,
            brief: brief,
            events: events,
            stagedSyncJson: stagedSyncJson,
            tsMs: max(self.tsMs, tsMs)
        )
    }

    private static let anonPrincipalHash = PrincipalHash.compute("", authRequired: false)
    private static let genericHumanHandles: Set<String> = ["", "human", "owner", "local", "user", "you"]
    private static let forbiddenPrincipalPrefixes = ["agent:", "role:", "system:", "store:", "node:"]

    /// Parses and validates a `GET /api/push/delta` response (`<= 64 KiB`).
    ///
    /// When `credentialPrincipal` is supplied, a server-stamped `principal_hash`
    /// is accepted only when it matches the raw `principalHash`, the sanitized
    /// non-generic viewer handle hash (matching server `sanitize_human_user`),
    /// or — for generic human handles such as `human:owner` — any valid
    /// non-`anon` 32-lowercase-hex viewer partition hash (with native caching
    /// still fenced on the caller's credential `principalHash` and `deviceId`).
    /// Older servers omitting `principal_hash` fall back to `principalHash`.
    public static func parseServerResponse(
        data: Data,
        expectedInstanceId: String,
        principalHash: String,
        credentialPrincipal: String? = nil,
        expectedStoreId: String? = nil,
        nowMs: Int64
    ) throws -> StagedDeltaRecord {
        guard data.count <= ImpromptuConstants.maxPushDeltaBytes else {
            throw BackgroundCacheError.deltaTooLarge(ImpromptuConstants.maxPushDeltaBytes)
        }
        guard PrincipalHash.isValid(principalHash) else {
            throw BackgroundCacheError.invalidDelta("invalid principalHash")
        }
        let parsed: JSONValue
        do {
            parsed = try JSONValue.parse(
                data: data,
                maxBytes: ImpromptuConstants.maxPushDeltaBytes,
                rejectTier1Keys: true
            )
        } catch {
            throw BackgroundCacheError.invalidDelta("malformed JSON (\(error))")
        }
        let record = try fromJSONValue(
            parsed,
            fallbackPrincipalHash: principalHash,
            fallbackTsMs: nowMs,
            allowStagedSyncJson: false
        )
        guard record.instanceId == expectedInstanceId else {
            throw BackgroundCacheError.identityMismatch
        }
        if let expectedStoreId {
            guard !expectedStoreId.isEmpty, record.storeId == expectedStoreId else {
                throw BackgroundCacheError.identityMismatch
            }
        }
        guard isAllowedServerPrincipalHash(
            record.principalHash,
            expectedPrincipalHash: principalHash,
            credentialPrincipal: credentialPrincipal
        ) else {
            throw BackgroundCacheError.identityMismatch
        }
        return record
    }

    private static func parseStrictPrincipalHash(_ raw: JSONValue?) throws -> String? {
        guard let raw else { return nil }
        guard let str = raw.stringValue, PrincipalHash.isValid(str) else {
            throw BackgroundCacheError.invalidDelta("missing or invalid principalHash")
        }
        return str
    }

    private static func asciiLowercased(_ value: String) -> String {
        var out = String.UnicodeScalarView()
        out.reserveCapacity(value.unicodeScalars.count)
        for scalar in value.unicodeScalars {
            if scalar.value >= 0x41, scalar.value <= 0x5A,
               let lowered = UnicodeScalar(scalar.value + 0x20) {
                out.append(lowered)
            } else {
                out.append(scalar)
            }
        }
        return String(out)
    }

    /// Mirrors `clients/web/src/lib.rs` `sanitize_human_user` for the first comma-delimited
    /// principal token, returning `nil` for empty or non-human principals and `""`
    /// when a human principal has no surviving ASCII handle characters.
    private static func sanitizeHumanViewerHandle(_ principal: String) -> String? {
        let first = principal.split(separator: ",", maxSplits: 1, omittingEmptySubsequences: false)
            .first
            .map(String.init) ?? ""
        let trimmed = first.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let lower = asciiLowercased(trimmed)
        for prefix in forbiddenPrincipalPrefixes where lower.hasPrefix(prefix) {
            return nil
        }
        let hasHumanPrefix = lower.hasPrefix("human:")
        if !hasHumanPrefix, lower.contains(":") {
            return nil
        }
        let stripped = (hasHumanPrefix ? String(lower.dropFirst(6)) : lower)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let withoutLeadingAt = stripped.drop(while: { $0 == "@" })
        let localPart = withoutLeadingAt.split(separator: "@", maxSplits: 1, omittingEmptySubsequences: false)
            .first ?? Substring()
        var clean = String.UnicodeScalarView()
        for scalar in localPart.unicodeScalars {
            let v = scalar.value
            let isLowerAlpha = (0x61...0x7A).contains(v)
            let isDigit = (0x30...0x39).contains(v)
            let isPunct = v == 0x2E || v == 0x5F || v == 0x2D
            if isLowerAlpha || isDigit || isPunct {
                clean.append(scalar)
                if clean.count == 64 { break }
            }
        }
        return String(clean)
    }

    private static func isAllowedServerPrincipalHash(
        _ candidate: String,
        expectedPrincipalHash: String,
        credentialPrincipal: String?
    ) -> Bool {
        guard PrincipalHash.isValid(candidate), PrincipalHash.isValid(expectedPrincipalHash) else {
            return false
        }
        guard let credentialPrincipal else {
            return candidate == expectedPrincipalHash
        }
        let authPH = PrincipalHash.compute(credentialPrincipal, authRequired: true)
        let unauthPH = PrincipalHash.compute(credentialPrincipal, authRequired: false)
        guard expectedPrincipalHash == authPH || expectedPrincipalHash == unauthPH else {
            return false
        }
        if expectedPrincipalHash == anonPrincipalHash {
            return candidate == anonPrincipalHash
        }
        if candidate == expectedPrincipalHash {
            return true
        }
        guard candidate != anonPrincipalHash,
              let handle = sanitizeHumanViewerHandle(credentialPrincipal) else {
            return false
        }
        if genericHumanHandles.contains(handle) {
            return true
        }
        return candidate == PrincipalHash.compute(handle, authRequired: true)
    }

    public static func fromJSONValue(
        _ value: JSONValue,
        fallbackPrincipalHash: String? = nil,
        fallbackTsMs: Int64 = 0,
        allowStagedSyncJson: Bool = true
    ) throws -> StagedDeltaRecord {
        guard let obj = value.objectValue else {
            throw BackgroundCacheError.invalidDelta("expected JSON object")
        }
        if let rawV = obj["v"], rawV.safeInt64Value != 1 {
            throw BackgroundCacheError.invalidDelta("unsupported version")
        }
        let instanceId = (obj["instanceId"]?.stringValue ?? obj["instance_id"]?.stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard Identifiers.isValidVersionToken(instanceId) else {
            throw BackgroundCacheError.invalidDelta("invalid instance_id")
        }
        let camelPH = try parseStrictPrincipalHash(obj["principalHash"])
        let snakePH = try parseStrictPrincipalHash(obj["principal_hash"])
        if let camelPH, let snakePH, camelPH != snakePH {
            throw BackgroundCacheError.invalidDelta("conflicting principalHash fields")
        }
        guard let ph = camelPH ?? snakePH ?? fallbackPrincipalHash,
              PrincipalHash.isValid(ph) else {
            throw BackgroundCacheError.invalidDelta("missing or invalid principalHash")
        }
        let storeId = (obj["storeId"]?.stringValue ?? obj["store_id"]?.stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !storeId.isEmpty, storeId.utf8.count <= 128 else {
            throw BackgroundCacheError.invalidDelta("invalid store_id")
        }
        let storeUidRaw = (obj["storeUid"]?.stringValue ?? obj["store_uid"]?.stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let storeUid = storeUidRaw.isEmpty ? nil : storeUidRaw
        let schemaRaw = obj["schemaVersion"]?.safeInt64Value ?? obj["schema_version"]?.safeInt64Value
        let schemaVersion = schemaRaw.flatMap { $0 >= 1 ? $0 : nil }
        let revEpochRaw = (obj["revEpoch"]?.stringValue ?? obj["rev_epoch"]?.stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let revEpoch = revEpochRaw.isEmpty ? nil : revEpochRaw
        let aclRaw = obj["aclEpoch"]?.safeInt64Value ?? obj["acl_epoch"]?.safeInt64Value
        let aclEpoch = aclRaw.flatMap { $0 >= 0 ? $0 : nil }
        let viewerScopeRaw = (obj["viewerScope"]?.stringValue ?? obj["viewer_scope"]?.stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let viewerScope = viewerScopeRaw.isEmpty ? nil : viewerScopeRaw
        let sinceSeq = obj["sinceSeq"]?.safeInt64Value ?? obj["since_seq"]?.safeInt64Value ?? 0
        guard let headSeq = obj["headSeq"]?.safeInt64Value ?? obj["head_seq"]?.safeInt64Value,
              headSeq >= 0, sinceSeq >= 0 else {
            throw BackgroundCacheError.invalidDelta("invalid sequence numbers")
        }
        let floorSeq = obj["eventsFloorSeq"]?.safeInt64Value ?? obj["events_floor_seq"]?.safeInt64Value ?? 0
        guard floorSeq >= 0 else {
            throw BackgroundCacheError.invalidDelta("invalid events_floor_seq")
        }
        let nextRaw = obj["nextSince"]?.safeInt64Value ?? obj["next_since"]?.safeInt64Value
        let nextSince = nextRaw.flatMap { $0 >= 0 ? $0 : nil }
        let hasMore = (obj["hasMore"]?.boolValue ?? obj["has_more"]?.boolValue) == true
        let truncated = obj["truncated"]?.boolValue == true
        let resyncRequired = (obj["resyncRequired"]?.boolValue ?? obj["resync_required"]?.boolValue) == true
        let tsRaw = obj["tsMs"]?.safeInt64Value ?? obj["ts_ms"]?.safeInt64Value ?? fallbackTsMs
        func objectSlice(_ key: String) -> [JSONValue] {
            guard let arr = obj[key]?.arrayValue else { return [] }
            return Array(arr.filter { $0.objectValue != nil }.prefix(100))
        }
        let stagedSyncJson: String?
        if allowStagedSyncJson,
           let rawSync = obj["stagedSyncJson"]?.stringValue ?? obj["staged_sync_json"]?.stringValue,
           !rawSync.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
           rawSync.utf16.count <= ImpromptuConstants.maxStagedSyncBytes,
           rawSync.utf8.count <= ImpromptuConstants.maxStagedSyncBytes {
            stagedSyncJson = rawSync
        } else {
            stagedSyncJson = nil
        }
        return StagedDeltaRecord(
            instanceId: instanceId,
            principalHash: ph,
            storeId: storeId,
            storeUid: storeUid,
            schemaVersion: schemaVersion,
            revEpoch: revEpoch,
            aclEpoch: aclEpoch,
            viewerScope: viewerScope,
            sinceSeq: sinceSeq,
            headSeq: headSeq,
            eventsFloorSeq: floorSeq,
            nextSince: nextSince,
            hasMore: hasMore,
            truncated: truncated,
            resyncRequired: resyncRequired,
            badges: BackgroundBadges.fromJSONValue(obj["badges"]),
            messages: objectSlice("messages"),
            threads: objectSlice("threads"),
            inbox: objectSlice("inbox"),
            brief: objectSlice("brief"),
            events: objectSlice("events"),
            stagedSyncJson: stagedSyncJson,
            tsMs: max(0, tsRaw)
        )
    }

    public func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "v": .int(1),
            "instanceId": .string(instanceId),
            "principalHash": .string(principalHash),
            "storeId": .string(storeId),
            "sinceSeq": .int(sinceSeq),
            "headSeq": .int(headSeq),
            "eventsFloorSeq": .int(eventsFloorSeq),
            "resyncRequired": .bool(resyncRequired),
            "badges": badges.toJSONValue(),
            "messages": .array(messages),
            "threads": .array(threads),
            "inbox": .array(inbox),
            "brief": .array(brief),
            "tsMs": .int(tsMs),
        ]
        if let storeUid { obj["storeUid"] = .string(storeUid) }
        if let schemaVersion { obj["schemaVersion"] = .int(schemaVersion) }
        if let revEpoch { obj["revEpoch"] = .string(revEpoch) }
        if let aclEpoch { obj["aclEpoch"] = .int(aclEpoch) }
        if let viewerScope { obj["viewerScope"] = .string(viewerScope) }
        if let nextSince { obj["nextSince"] = .int(nextSince) }
        if hasMore { obj["hasMore"] = .bool(true) }
        if truncated { obj["truncated"] = .bool(true) }
        if !events.isEmpty { obj["events"] = .array(events) }
        if let stagedSyncJson, !stagedSyncJson.isEmpty {
            obj["stagedSyncJson"] = .string(stagedSyncJson)
        }
        return .object(obj)
    }

    /// Extracts a compact alert preview for zero-content `wake` notifications.
    public func summaryPreview() -> (title: String, body: String, route: InstanceRoute)? {
        if let item = inbox.last?.objectValue,
           let title = item["title"]?.stringValue.map({ Self.clip($0, max: 240) }),
           !title.isEmpty {
            if let route = previewRoute(view: "needs_you", channel: item["channel"]?.stringValue, item: item) {
                return ("Needs your input", title, route)
            }
        }
        if let msg = messages.last?.objectValue,
           let body = msg["body"]?.stringValue.map({ Self.clip($0, max: 240) }),
           !body.isEmpty {
            let author = Self.clip(msg["author"]?.stringValue ?? "Impromptu", max: 40)
            let channel = msg["channel"]?.stringValue
            let thread = msg["thread_id"]?.stringValue ?? msg["id"]?.stringValue
            let title: String
            if let channel, !channel.isEmpty {
                title = Self.clip("\(author) in #\(channel)", max: 80)
            } else {
                title = author
            }
            if let route = previewRoute(view: "chat", channel: channel, thread: thread, item: msg) {
                return (title, body, route)
            }
        }
        if let item = brief.last?.objectValue,
           let title = item["title"]?.stringValue.map({ Self.clip($0, max: 80) }),
           !title.isEmpty {
            let summary = Self.clip(item["summary"]?.stringValue ?? "", max: 240)
            if let route = previewRoute(
                view: "tasks",
                channel: item["channel"]?.stringValue,
                thread: item["id"]?.stringValue,
                item: item
            ) {
                return (title, summary.isEmpty ? title : summary, route)
            }
        }
        return nil
    }

    private func previewStore(from item: [String: JSONValue]) throws -> String? {
        let raw: String
        if let val = item["store_id"], !val.isNull {
            guard let str = val.stringValue else {
                throw URLValidationError.invalidRouteToken("store")
            }
            raw = str
        } else if let val = item["store"], !val.isNull {
            guard let str = val.stringValue else {
                throw URLValidationError.invalidRouteToken("store")
            }
            raw = str
        } else {
            raw = storeId
        }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Identifiers.isValidSpaceId(trimmed) else {
            throw URLValidationError.invalidRouteToken("store")
        }
        return trimmed == "default" ? nil : trimmed
    }

    private func previewRoute(
        view: String,
        channel: String?,
        thread: String? = nil,
        item: [String: JSONValue]
    ) -> InstanceRoute? {
        let scoped = try? InstanceRoute(
            view: view,
            channel: channel,
            thread: thread,
            store: previewStore(from: item)
        )
        return scoped ?? (try? InstanceRoute(view: view))
    }

    static func clip(_ raw: String, max maxChars: Int) -> String {
        let cleaned = raw
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .unicodeScalars
            .compactMap { s -> UnicodeScalar? in
                if s.value == 0x09 || s.value == 0x0A || s.value == 0x0D { return " " }
                if s.value < 0x20 || s.value == 0x7F { return nil }
                return s
            }
        let str = String(String.UnicodeScalarView(cleaned))
        if str.count <= maxChars { return str }
        guard maxChars > 1 else { return String(str.prefix(maxChars)) }
        return String(str.prefix(maxChars - 1)) + "…"
    }
}

/// Persisted cursor, conditional-GET `ETag`, and Option B sync fences for one pairing's delta stream.
public struct DeltaCursorState: Codable, Equatable, Sendable {
    public var sinceSeq: Int64
    public var etag: String?
    public var etagKey: String?
    public var lastFetchAtMs: Int64?
    public var lastSuccessAtMs: Int64?
    public var storeId: String
    public var storeUid: String?
    public var schemaVersion: Int64?
    public var revEpoch: String?
    public var aclEpoch: Int64?
    public var viewerScope: String?

    public init(
        sinceSeq: Int64 = 0,
        etag: String? = nil,
        etagKey: String? = nil,
        lastFetchAtMs: Int64? = nil,
        lastSuccessAtMs: Int64? = nil,
        storeId: String = "default",
        storeUid: String? = nil,
        schemaVersion: Int64? = nil,
        revEpoch: String? = nil,
        aclEpoch: Int64? = nil,
        viewerScope: String? = nil
    ) {
        self.sinceSeq = max(0, sinceSeq)
        self.etag = etag
        self.etagKey = etagKey
        self.lastFetchAtMs = lastFetchAtMs
        self.lastSuccessAtMs = lastSuccessAtMs
        self.storeId = storeId
        self.storeUid = storeUid
        self.schemaVersion = schemaVersion
        self.revEpoch = revEpoch
        self.aclEpoch = aclEpoch
        self.viewerScope = viewerScope
    }
}

/// Per-`pairing_id` badge and unread counter shared across NSE, main app, and Zone A.
public struct PairingBadgeEntry: Codable, Equatable, Sendable {
    public let badgeCount: Int
    public let unreadCount: Int
    public let updatedAtMs: Int64

    public init(badgeCount: Int, unreadCount: Int, updatedAtMs: Int64) {
        let cap = ImpromptuConstants.maxBadgeCount
        self.badgeCount = min(max(badgeCount, 0), cap)
        self.unreadCount = min(max(unreadCount, 0), cap)
        self.updatedAtMs = updatedAtMs
    }
}

/// Trigger initiating a bounded `/api/push/delta` pull.
public enum BackgroundRefreshTrigger: String, Equatable, Sendable {
    case nseE2EE
    case nseWake
    case silentPush
    case appRefresh

    public var minIntervalMs: Int64 {
        switch self {
        case .nseWake: return 2_000
        case .nseE2EE: return 5_000
        case .silentPush: return 60_000
        case .appRefresh: return 300_000
        }
    }

    public var timeoutSeconds: TimeInterval {
        switch self {
        case .nseE2EE: return ImpromptuConstants.nseDeltaTimeoutSeconds
        case .nseWake: return ImpromptuConstants.nseWakeTimeoutSeconds
        case .silentPush, .appRefresh: return ImpromptuConstants.backgroundDeltaTimeoutSeconds
        }
    }
}

/// Reason a background delta pull was skipped before issuing network I/O.
public enum BackgroundRefreshSkipReason: String, Equatable, Sendable {
    case offline
    case lowPower
    case lowData
    case lowStorage
    case rateLimited
    case backoff
    case missingProfile
    case demoMode
}

/// Deterministic `BGAppRefreshTask` / `BGProcessingTask` guard and exponential backoff policy.
public struct BackgroundRefreshScheduler: Codable, Equatable, Sendable {
    public struct PairingState: Codable, Equatable, Sendable {
        public var lastAttemptAtMs: Int64?
        public var consecutiveFailures: Int
        public var backoffUntilMs: Int64?

        public init(lastAttemptAtMs: Int64? = nil, consecutiveFailures: Int = 0, backoffUntilMs: Int64? = nil) {
            self.lastAttemptAtMs = lastAttemptAtMs
            self.consecutiveFailures = max(0, consecutiveFailures)
            self.backoffUntilMs = backoffUntilMs
        }
    }

    public var baseIntervalSeconds: TimeInterval
    public var constrainedIntervalSeconds: TimeInterval
    public var maxBackoffSeconds: TimeInterval
    public var bundleCheckIntervalMs: Int64
    public var pairings: [String: PairingState]
    public var lastBundleCheckAtMs: Int64?

    public init(
        baseIntervalSeconds: TimeInterval = ImpromptuConstants.bgAppRefreshBaseIntervalSeconds,
        constrainedIntervalSeconds: TimeInterval = ImpromptuConstants.bgAppRefreshConstrainedIntervalSeconds,
        maxBackoffSeconds: TimeInterval = ImpromptuConstants.bgAppRefreshMaxBackoffSeconds,
        bundleCheckIntervalMs: Int64 = ImpromptuConstants.bgBundleProcessingIntervalMs,
        pairings: [String: PairingState] = [:],
        lastBundleCheckAtMs: Int64? = nil
    ) {
        self.baseIntervalSeconds = max(60, baseIntervalSeconds)
        self.constrainedIntervalSeconds = max(self.baseIntervalSeconds, constrainedIntervalSeconds)
        self.maxBackoffSeconds = max(self.baseIntervalSeconds, maxBackoffSeconds)
        self.bundleCheckIntervalMs = max(60_000, bundleCheckIntervalMs)
        self.pairings = pairings
        self.lastBundleCheckAtMs = lastBundleCheckAtMs
    }

    public func evaluate(
        trigger: BackgroundRefreshTrigger,
        environment: NetworkEnvironment,
        pairingId: String,
        nowMs: Int64
    ) -> BackgroundRefreshSkipReason? {
        guard environment.isSatisfied else { return .offline }
        guard !environment.isLowStorage else { return .lowStorage }
        if trigger != .nseWake {
            if environment.isLowPowerMode { return .lowPower }
            if environment.isConstrained { return .lowData }
        }
        let state = pairings[pairingId.lowercased()]
        if (trigger == .appRefresh || trigger == .silentPush),
           let until = state?.backoffUntilMs,
           nowMs < until {
            return .backoff
        }
        if let last = state?.lastAttemptAtMs,
           nowMs >= last,
           nowMs - last < trigger.minIntervalMs {
            return .rateLimited
        }
        return nil
    }

    public mutating func recordSuccess(pairingId: String, nowMs: Int64) {
        pairings[pairingId.lowercased()] = PairingState(
            lastAttemptAtMs: nowMs,
            consecutiveFailures: 0,
            backoffUntilMs: nil
        )
    }

    public mutating func recordFailure(pairingId: String, retryAfterSeconds: Int?, nowMs: Int64) {
        let key = pairingId.lowercased()
        var state = pairings[key] ?? PairingState()
        state.lastAttemptAtMs = nowMs
        state.consecutiveFailures = min(state.consecutiveFailures + 1, 10)
        let factor = Double(1 << min(state.consecutiveFailures, 10))
        var delay = min(maxBackoffSeconds, baseIntervalSeconds * factor)
        if let retryAfterSeconds, retryAfterSeconds > 0 {
            delay = min(maxBackoffSeconds, max(delay, Double(retryAfterSeconds)))
        }
        state.backoffUntilMs = nowMs + Int64(delay * 1_000.0)
        pairings[key] = state
    }

    public mutating func removePairing(_ pairingId: String) {
        pairings.removeValue(forKey: pairingId.lowercased())
    }

    public func nextAppRefreshDelaySeconds(
        environment: NetworkEnvironment,
        activePairingIds: [String],
        nowMs: Int64
    ) -> TimeInterval? {
        guard !activePairingIds.isEmpty else { return nil }
        let base = (environment.isLowPowerMode || environment.isConstrained || environment.isLowStorage)
            ? constrainedIntervalSeconds
            : baseIntervalSeconds
        // If every active pairing is currently backing off, wait until the earliest one unlocks.
        var earliestBackoff: TimeInterval?
        for pairingId in activePairingIds {
            guard let state = pairings[pairingId.lowercased()],
                  let until = state.backoffUntilMs,
                  until > nowMs else {
                return base
            }
            let remaining = Double(until - nowMs) / 1_000.0
            earliestBackoff = earliestBackoff.map { min($0, remaining) } ?? remaining
        }
        return min(maxBackoffSeconds, max(base, earliestBackoff ?? base))
    }

    public func evaluateBundleProcessing(
        environment: NetworkEnvironment,
        autoCheckEnabled: Bool,
        nowMs: Int64
    ) -> Bool {
        guard autoCheckEnabled,
              environment.isSatisfied,
              !environment.isExpensive,
              !environment.isConstrained,
              !environment.isLowPowerMode,
              !environment.isLowStorage else {
            return false
        }
        if let last = lastBundleCheckAtMs, nowMs >= last, nowMs - last < bundleCheckIntervalMs {
            return false
        }
        return true
    }

    public mutating func recordBundleCheck(nowMs: Int64) {
        lastBundleCheckAtMs = nowMs
    }
}

/// Process-wide mutex table paired with short-lived POSIX `flock` for synchronous
/// main-app and NSE file access. Never hold across `await` or network I/O (avoids 0xdead10cc).
private final class SharedFileLockRegistry: @unchecked Sendable {
    static let shared = SharedFileLockRegistry()
    private let guardLock = NSLock()
    private var locks: [String: NSLock] = [:]
    private var clearGenerations: [String: UInt64] = [:]

    func mutex(for path: String) -> NSLock {
        guardLock.lock()
        defer { guardLock.unlock() }
        if let existing = locks[path] {
            return existing
        }
        let created = NSLock()
        locks[path] = created
        return created
    }

    func clearGeneration(for key: String) -> UInt64 {
        guardLock.lock()
        defer { guardLock.unlock() }
        return clearGenerations[key, default: 0]
    }

    func bumpClearGeneration(for key: String) {
        guardLock.lock()
        clearGenerations[key, default: 0] &+= 1
        guardLock.unlock()
    }
}

/// Shared App Group container backing per-`pairing_id` staged deltas, cursors,
/// non-secret NSE routing profiles, badge/unread counts, scheduler state, and outbox storage.
public final class AppGroupDeltaCache: @unchecked Sendable {
    public let rootURL: URL
    public let maxEntries: Int
    public let maxTotalBytes: Int
    public let ttlMs: Int64

    private let fileManager: FileManager
    private let profilesURL: URL
    private let badgesURL: URL
    private let schedulerURL: URL
    private let activeSessionsURL: URL
    private let locksURL: URL
    private let pairingsURL: URL

    public init(
        rootURL: URL,
        maxEntries: Int = ImpromptuConstants.maxStagedDeltaEntries,
        maxTotalBytes: Int = ImpromptuConstants.maxStagedDeltaTotalBytes,
        ttlMs: Int64 = ImpromptuConstants.stagedDeltaTTLMs,
        fileManager: FileManager = .default
    ) {
        self.rootURL = rootURL.standardizedFileURL
        self.maxEntries = max(1, maxEntries)
        self.maxTotalBytes = max(ImpromptuConstants.maxPushDeltaBytes, maxTotalBytes)
        self.ttlMs = max(1_000, ttlMs)
        self.fileManager = fileManager
        self.profilesURL = self.rootURL.appendingPathComponent("profiles.json")
        self.badgesURL = self.rootURL.appendingPathComponent("badges.json")
        self.schedulerURL = self.rootURL.appendingPathComponent("scheduler.json")
        self.activeSessionsURL = self.rootURL.appendingPathComponent("active_sessions.json")
        self.locksURL = self.rootURL.appendingPathComponent("locks", isDirectory: true)
        self.pairingsURL = self.rootURL.appendingPathComponent("pairings", isDirectory: true)
    }

    public static func resolveContainerURL(
        appGroupIdentifier: String,
        fileManager: FileManager = .default,
        fallbackBaseURL: URL? = nil
    ) -> URL {
        if let groupURL = fileManager.containerURL(forSecurityApplicationGroupIdentifier: appGroupIdentifier) {
            return groupURL
                .appendingPathComponent("Library", isDirectory: true)
                .appendingPathComponent("Application Support", isDirectory: true)
                .appendingPathComponent("ImpromptuBackground", isDirectory: true)
        }
        let base = fallbackBaseURL
            ?? fileManager.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? fileManager.temporaryDirectory
        return base.appendingPathComponent("ImpromptuBackground", isDirectory: true)
    }

    public func pairingDirectory(for pairingId: String) throws -> URL {
        let canonical = try canonicalPairingId(pairingId)
        let dir = pairingsURL.appendingPathComponent(canonical, isDirectory: true)
        try rejectSymlink(dir)
        return dir
    }

    public func outboxDirectory(for pairingId: String) throws -> URL {
        let dir = try pairingDirectory(for: pairingId).appendingPathComponent("outbox", isDirectory: true)
        try rejectSymlink(dir)
        return dir
    }

    // MARK: - Profiles

    public func upsertProfile(_ profile: PairingBackgroundProfile) throws {
        let canonical = try canonicalPairingId(profile.pairingId)
        try withLock(name: "meta") {
            var map = try loadCodable([String: PairingBackgroundProfile].self, at: profilesURL, maxBytes: 256 * 1024) ?? [:]
            let prior = map[canonical]
            map[canonical] = profile
            try saveCodable(map, at: profilesURL)
            if let prior,
               prior.instanceId != profile.instanceId
                   || prior.principalHash != profile.principalHash
                   || prior.deviceId != profile.deviceId {
                if prior.instanceId != profile.instanceId || prior.principalHash != profile.principalHash {
                    var badges = (try? loadCodable([String: PairingBadgeEntry].self, at: badgesURL, maxBytes: 64 * 1024)) ?? [:]
                    if badges.removeValue(forKey: canonical) != nil {
                        try saveCodable(badges, at: badgesURL)
                    }
                }
                // Strict lock order: meta -> p-<pairingId>, matching wipePairing and stageDelta.
                try withPairingLock(canonical) {
                    bumpClearGeneration(forCanonical: canonical)
                    let dir = try pairingDirectory(for: canonical)
                    try? fileManager.removeItem(at: dir.appendingPathComponent("deltas.json"))
                    try? fileManager.removeItem(at: dir.appendingPathComponent("cursor.json"))
                }
            }
        }
    }

    public func profile(forPairingId pairingId: String) throws -> PairingBackgroundProfile? {
        let canonical = try canonicalPairingId(pairingId)
        return try withLock(name: "meta") {
            let map = try loadCodable([String: PairingBackgroundProfile].self, at: profilesURL, maxBytes: 256 * 1024) ?? [:]
            return map[canonical]
        }
    }

    /// Returns `true` only when `profiles.json` is read cleanly and lacks `pairingId`.
    /// Before-first-unlock and transient I/O errors return `false` so live sessions are kept.
    public func isPairingConfirmedAbsent(_ pairingId: String) -> Bool {
        do {
            return try profile(forPairingId: pairingId) == nil
        } catch {
            return false
        }
    }

    public func profile(forRouteId routeId: String) throws -> PairingBackgroundProfile? {
        guard PushCrypto.isValidRouteId(routeId) else { return nil }
        return try withLock(name: "meta") {
            let map = try loadCodable([String: PairingBackgroundProfile].self, at: profilesURL, maxBytes: 256 * 1024) ?? [:]
            return map.values.first { $0.pushEnabled && $0.routeId == routeId }
        }
    }

    public func allProfiles() throws -> [PairingBackgroundProfile] {
        try withLock(name: "meta") {
            let map = try loadCodable([String: PairingBackgroundProfile].self, at: profilesURL, maxBytes: 256 * 1024) ?? [:]
            return map.values.sorted { $0.pairingId < $1.pairingId }
        }
    }

    // MARK: - Badges

    @discardableResult
    public func setBadge(
        forPairingId pairingId: String,
        badgeCount: Int,
        unreadCount: Int,
        nowMs: Int64,
        requireProfileInstanceId: String? = nil,
        requireProfilePrincipalHash: String? = nil,
        requireProfileDeviceId: String? = nil
    ) throws -> Int {
        let canonical = try canonicalPairingId(pairingId)
        return try withLock(name: "meta") {
            var map = try loadCodable([String: PairingBadgeEntry].self, at: badgesURL, maxBytes: 64 * 1024) ?? [:]
            if requireProfileInstanceId != nil || requireProfilePrincipalHash != nil || requireProfileDeviceId != nil,
               !(try hasMatchingProfileLocked(
                   canonical: canonical,
                   instanceId: requireProfileInstanceId,
                   principalHash: requireProfilePrincipalHash,
                   deviceId: requireProfileDeviceId
               )) {
                return Self.sumBadges(map)
            }
            map[canonical] = PairingBadgeEntry(badgeCount: badgeCount, unreadCount: unreadCount, updatedAtMs: nowMs)
            try saveCodable(map, at: badgesURL)
            return Self.sumBadges(map)
        }
    }

    @discardableResult
    public func clearBadge(forPairingId pairingId: String) throws -> Int {
        let canonical = try canonicalPairingId(pairingId)
        return try withLock(name: "meta") {
            var map = try loadCodable([String: PairingBadgeEntry].self, at: badgesURL, maxBytes: 64 * 1024) ?? [:]
            map.removeValue(forKey: canonical)
            try saveCodable(map, at: badgesURL)
            return Self.sumBadges(map)
        }
    }

    public func badgeSnapshot() throws -> [String: PairingBadgeEntry] {
        try withLock(name: "meta") {
            try loadCodable([String: PairingBadgeEntry].self, at: badgesURL, maxBytes: 64 * 1024) ?? [:]
        }
    }

    public func totalBadgeCount() throws -> Int {
        Self.sumBadges(try badgeSnapshot())
    }

    private static func sumBadges(_ map: [String: PairingBadgeEntry]) -> Int {
        var total = 0
        for entry in map.values {
            total = min(ImpromptuConstants.maxBadgeCount, total + max(0, entry.badgeCount))
        }
        return total
    }

    // MARK: - Scheduler State

    public func loadScheduler() -> BackgroundRefreshScheduler {
        (try? withLock(name: "meta") {
            try loadCodable(BackgroundRefreshScheduler.self, at: schedulerURL, maxBytes: 128 * 1024)
        }) ?? BackgroundRefreshScheduler()
    }

    public func mutateScheduler<T>(_ body: (inout BackgroundRefreshScheduler) -> T) throws -> T {
        try withLock(name: "meta") {
            var sched = (try? loadCodable(BackgroundRefreshScheduler.self, at: schedulerURL, maxBytes: 128 * 1024))
                ?? BackgroundRefreshScheduler()
            let result = body(&sched)
            try saveCodable(sched, at: schedulerURL)
            return result
        }
    }

    public func mutateSchedulerIfProfileExists(
        forPairingId pairingId: String,
        instanceId: String? = nil,
        principalHash: String? = nil,
        deviceId: String? = nil,
        _ body: (inout BackgroundRefreshScheduler) -> Void
    ) throws {
        let canonical = try canonicalPairingId(pairingId)
        try withLock(name: "meta") {
            guard try hasMatchingProfileLocked(
                canonical: canonical,
                instanceId: instanceId,
                principalHash: principalHash,
                deviceId: deviceId
            ) else { return }
            var sched = (try? loadCodable(BackgroundRefreshScheduler.self, at: schedulerURL, maxBytes: 128 * 1024))
                ?? BackgroundRefreshScheduler()
            body(&sched)
            try saveCodable(sched, at: schedulerURL)
        }
    }

    /// Tracks pairings that dispatched a background `URLSession` upload so disconnect after
    /// cold relaunch (or after an earlier cache wipe on revocation) still re-attaches and
    /// cancels deferred system uploads. Cleared only once uploads finish or cancel.
    func setBackgroundSessionActive(_ active: Bool, forPairingId pairingId: String) throws {
        let canonical = try canonicalPairingId(pairingId)
        try withLock(name: "meta") {
            var set = (try? loadCodable(Set<String>.self, at: activeSessionsURL, maxBytes: 64 * 1024)) ?? []
            let changed = active ? set.insert(canonical).inserted : (set.remove(canonical) != nil)
            guard changed else { return }
            if set.isEmpty {
                try? fileManager.removeItem(at: activeSessionsURL)
            } else {
                try saveCodable(set.sorted(), at: activeSessionsURL)
            }
        }
    }

    public func hasActiveBackgroundSession(forPairingId pairingId: String) -> Bool {
        guard let canonical = try? canonicalPairingId(pairingId) else { return false }
        return (try? withLock(name: "meta") {
            let set = (try? loadCodable(Set<String>.self, at: activeSessionsURL, maxBytes: 64 * 1024)) ?? []
            return set.contains(canonical)
        }) ?? false
    }

    private func hasMatchingProfileLocked(
        canonical: String,
        instanceId: String?,
        principalHash: String? = nil,
        deviceId: String? = nil
    ) throws -> Bool {
        let profiles = try loadCodable([String: PairingBackgroundProfile].self, at: profilesURL, maxBytes: 256 * 1024) ?? [:]
        guard let profile = profiles[canonical] else { return false }
        if let instanceId, profile.instanceId != instanceId { return false }
        if let principalHash, profile.principalHash != principalHash { return false }
        if let deviceId, profile.deviceId != deviceId { return false }
        return true
    }

    // MARK: - Staged Deltas & Cursors

    private struct StoredDeltaEntry {
        let stagedAtMs: Int64
        let byteCount: Int
        /// Native-only `PrincipalHash.compute(creds.principal)` fence (never sent over `ImpHost`).
        let ownerPrincipalHash: String
        /// Native-only paired `deviceId` fence (`nil` only for legacy or unit-staged entries).
        let ownerDeviceId: String?
        let record: StagedDeltaRecord
    }

    private static func hasConflictingStoreUid(_ lhs: String?, _ rhs: String?) -> Bool {
        guard let lhs, let rhs else { return false }
        return !uidMatches(lhs, rhs)
    }

    /// Truncates a `store_uid` into the 12-character weak-ETag token (`plugins/store_http/src/etag.rs`).
    public static func sanitizeUidToken(_ raw: String) -> String {
        var out = String.UnicodeScalarView()
        for scalar in raw.unicodeScalars where out.count < 12 {
            let v = scalar.value
            if (v >= 0x30 && v <= 0x39)
                || (v >= 0x41 && v <= 0x5A)
                || (v >= 0x61 && v <= 0x7A)
                || v == 0x2D
                || v == 0x5F {
                out.append(scalar)
            }
        }
        return out.isEmpty ? "0" : String(out)
    }

    /// Matches full `store_uid`s or 12-character ETag-truncated tokens identically to `push_client.ts`.
    public static func uidMatches(_ a: String, _ b: String) -> Bool {
        a == b
            || (a.count == 12 && b.count > 12 && sanitizeUidToken(b) == a)
            || (b.count == 12 && a.count > 12 && sanitizeUidToken(a) == b)
    }

    /// Parses a 6-part weak/strong Store ETag: `W/"<domain>:<uid>:<viewer>:<domain_rev>:<viewer_rev>:<qhash>"`.
    public static func parseDomainRevEtag(
        _ raw: String?
    ) -> (domain: String, storeUid: String, viewerScope: String, domainRev: Int64, viewerRev: Int64, qhash: String)? {
        guard var trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }
        if trimmed.hasPrefix("W/") {
            trimmed = String(trimmed.dropFirst(2))
        }
        guard trimmed.count >= 2, trimmed.hasPrefix("\""), trimmed.hasSuffix("\"") else {
            return nil
        }
        let inner = String(trimmed.dropFirst().dropLast())
        var parts: [Substring] = []
        parts.reserveCapacity(6)
        var end = inner.endIndex
        for _ in 0..<5 {
            guard let colon = inner[..<end].lastIndex(of: ":") else { return nil }
            parts.append(inner[inner.index(after: colon)..<end])
            end = colon
        }
        parts.append(inner[..<end])
        let qhash = String(parts[0])
        guard let viewerRev = Int64(parts[1]), viewerRev >= 0,
              let domainRev = Int64(parts[2]), domainRev >= 0 else {
            return nil
        }
        let viewerScope = String(parts[3])
        let storeUid = String(parts[4])
        let domain = String(parts[5])
        guard !domain.isEmpty, !storeUid.isEmpty, !viewerScope.isEmpty, !qhash.isEmpty else {
            return nil
        }
        return (domain, storeUid, viewerScope, domainRev, viewerRev, qhash)
    }

    public func clearGeneration(forPairingId pairingId: String) -> UInt64 {
        guard let canonical = try? canonicalPairingId(pairingId) else { return 0 }
        return SharedFileLockRegistry.shared.clearGeneration(for: clearGenKey(canonical))
    }

    private func bumpClearGeneration(forCanonical canonical: String) {
        SharedFileLockRegistry.shared.bumpClearGeneration(for: clearGenKey(canonical))
    }

    private func clearGenKey(_ canonical: String) -> String {
        "\(rootURL.path)\0\(canonical)"
    }

    /// Maximum single-record byte ceiling when staging Option B `stagedSyncJson` payloads.
    public var maxStagedSyncRecordBytes: Int {
        min(maxTotalBytes, ImpromptuConstants.maxStagedDeltaReplyBytes - 1_024)
    }

    private static func matchesOwner(
        _ entry: StoredDeltaEntry,
        instanceId: String,
        principalHash: String,
        deviceId: String?
    ) -> Bool {
        guard entry.record.instanceId == instanceId,
              entry.ownerPrincipalHash == principalHash else {
            return false
        }
        if let deviceId, let storedDeviceId = entry.ownerDeviceId, storedDeviceId != deviceId {
            return false
        }
        return true
    }

    public func cursor(forPairingId pairingId: String) throws -> DeltaCursorState {
        let canonical = try canonicalPairingId(pairingId)
        return try withPairingLock(canonical) {
            let dir = try pairingDirectory(for: canonical)
            let url = dir.appendingPathComponent("cursor.json")
            return (try? loadCodable(DeltaCursorState.self, at: url, maxBytes: 16 * 1024)) ?? DeltaCursorState()
        }
    }

    public func recordNotModified(
        forPairingId pairingId: String,
        etag: String?,
        etagKey: String?,
        nowMs: Int64,
        requireProfileInstanceId: String? = nil,
        requireProfilePrincipalHash: String? = nil,
        requireProfileDeviceId: String? = nil
    ) throws {
        let canonical = try canonicalPairingId(pairingId)
        let write = {
            try self.withPairingLock(canonical) {
                let dir = try self.pairingDirectory(for: canonical)
                try self.ensureDirectory(dir)
                let url = dir.appendingPathComponent("cursor.json")
                var cur = (try? self.loadCodable(DeltaCursorState.self, at: url, maxBytes: 16 * 1024)) ?? DeltaCursorState()
                if let etag { cur.etag = etag }
                if let etagKey { cur.etagKey = etagKey }
                cur.lastFetchAtMs = nowMs
                cur.lastSuccessAtMs = nowMs
                try self.saveCodable(cur, at: url)
            }
        }
        if requireProfileInstanceId != nil || requireProfilePrincipalHash != nil || requireProfileDeviceId != nil {
            try withLock(name: "meta") {
                guard try hasMatchingProfileLocked(
                    canonical: canonical,
                    instanceId: requireProfileInstanceId,
                    principalHash: requireProfilePrincipalHash,
                    deviceId: requireProfileDeviceId
                ) else { return }
                try write()
            }
        } else {
            try write()
        }
    }

    @discardableResult
    public func stageDelta(
        _ delta: StagedDeltaRecord,
        forPairingId pairingId: String,
        etag: String?,
        etagKey: String?,
        nowMs: Int64,
        ownerPrincipalHash: String? = nil,
        ownerDeviceId: String? = nil,
        requireProfileInstanceId: String? = nil,
        requireProfilePrincipalHash: String? = nil,
        requireProfileDeviceId: String? = nil,
        allowStagedSync: Bool = false,
        expectedClearGeneration: UInt64? = nil
    ) throws -> Bool {
        let canonical = try canonicalPairingId(pairingId)
        let ownerPH = ownerPrincipalHash ?? delta.principalHash
        guard PrincipalHash.isValid(ownerPH) else {
            throw BackgroundCacheError.invalidDelta("invalid ownerPrincipalHash")
        }
        if let ownerDeviceId {
            guard !ownerDeviceId.isEmpty, ownerDeviceId.utf8.count <= 128 else {
                throw BackgroundCacheError.invalidDelta("invalid ownerDeviceId")
            }
        }
        let maxBaseEncodedBytes = ImpromptuConstants.maxPushDeltaBytes + 1_024
        let maxEncodedBytes: Int
        if delta.hasStagedSync {
            guard allowStagedSync else {
                throw BackgroundCacheError.invalidDelta("stagedSyncJson requires allowStagedSync")
            }
            guard let rawSync = delta.stagedSyncJson,
                  rawSync.utf16.count <= ImpromptuConstants.maxStagedSyncBytes,
                  rawSync.utf8.count <= ImpromptuConstants.maxStagedSyncBytes else {
                throw BackgroundCacheError.deltaTooLarge(ImpromptuConstants.maxStagedSyncBytes)
            }
            maxEncodedBytes = maxStagedSyncRecordBytes
        } else {
            maxEncodedBytes = maxBaseEncodedBytes
        }
        let deltaJSON = delta.toJSONValue()
        do {
            try deltaJSON.validate(
                maxBytes: maxEncodedBytes,
                maxDepth: max(1, ImpromptuConstants.maxEnvelopeDepth - 2),
                rejectTier1Keys: true
            )
        } catch JSONValidationError.maxBytesExceeded {
            throw BackgroundCacheError.deltaTooLarge(delta.hasStagedSync ? maxEncodedBytes : ImpromptuConstants.maxPushDeltaBytes)
        } catch {
            throw BackgroundCacheError.invalidDelta("delta failed validation (\(error))")
        }
        let encodedDelta: Data
        do {
            encodedDelta = try deltaJSON.encodeData()
        } catch {
            throw BackgroundCacheError.invalidDelta("failed to encode delta")
        }
        guard encodedDelta.count <= maxEncodedBytes else {
            throw BackgroundCacheError.deltaTooLarge(delta.hasStagedSync ? maxEncodedBytes : ImpromptuConstants.maxPushDeltaBytes)
        }
        let write: () throws -> Bool = {
            try self.withPairingLock(canonical) {
                if let expectedClearGeneration,
                   SharedFileLockRegistry.shared.clearGeneration(for: self.clearGenKey(canonical)) != expectedClearGeneration {
                    return false
                }
                let dir = try self.pairingDirectory(for: canonical)
                try self.ensureDirectory(dir)
                let deltasURL = dir.appendingPathComponent("deltas.json")
                let loaded = self.loadStoredDeltas(at: deltasURL)
                var storeUidRotated = false
                var fenceRotated = false
                var entries = loaded.filter { entry in
                    guard !self.isExpired(stagedAtMs: entry.stagedAtMs, nowMs: nowMs),
                          entry.record.instanceId == delta.instanceId,
                          entry.ownerPrincipalHash == ownerPH,
                          entry.ownerDeviceId == ownerDeviceId,
                          entry.record.principalHash == delta.principalHash else {
                        return false
                    }
                    if entry.record.storeId == delta.storeId {
                        if Self.hasConflictingStoreUid(entry.record.storeUid, delta.storeUid) {
                            storeUidRotated = true
                            return false
                        }
                        if let lhsSv = entry.record.schemaVersion, let rhsSv = delta.schemaVersion, lhsSv != rhsSv {
                            fenceRotated = true
                            return false
                        }
                        if let lhsRe = entry.record.revEpoch, let rhsRe = delta.revEpoch, lhsRe != rhsRe {
                            fenceRotated = true
                            return false
                        }
                    }
                    return true
                }
                let sameHead = { (entry: StoredDeltaEntry) -> Bool in
                    entry.record.storeId == delta.storeId && entry.record.headSeq == delta.headSeq
                }
                func refreshBadges(at idx: Int) {
                    let refreshed = entries[idx].record.withRefreshedBadges(delta.badges, tsMs: delta.tsMs)
                    let limit = refreshed.hasStagedSync ? self.maxStagedSyncRecordBytes : maxBaseEncodedBytes
                    if let bytes = try? refreshed.toJSONValue().encodeData().count,
                       bytes <= limit {
                        entries[idx] = StoredDeltaEntry(
                            stagedAtMs: entries[idx].stagedAtMs,
                            byteCount: bytes,
                            ownerPrincipalHash: ownerPH,
                            ownerDeviceId: ownerDeviceId,
                            record: refreshed
                        )
                    }
                }
                let newEntry = StoredDeltaEntry(
                    stagedAtMs: nowMs,
                    byteCount: encodedDelta.count,
                    ownerPrincipalHash: ownerPH,
                    ownerDeviceId: ownerDeviceId,
                    record: delta
                )
                if delta.resyncRequired {
                    entries.removeAll { $0.record.storeId == delta.storeId }
                    entries.append(newEntry)
                } else if let resyncIdx = entries.lastIndex(where: { sameHead($0) && $0.record.resyncRequired }) {
                    // Preserve a prior resyncRequired marker at the same headSeq; refresh badges only.
                    refreshBadges(at: resyncIdx)
                } else if delta.sinceSeq == delta.headSeq,
                          delta.isEmptyPayload,
                          !delta.hasMore,
                          !delta.truncated,
                          let lastIdx = entries.lastIndex(where: {
                              sameHead($0) && $0.record.storeUid == delta.storeUid
                          }) {
                    // Quiet catch-up poll: preserve earlier sinceSeq and payloads while refreshing badges.
                    refreshBadges(at: lastIdx)
                } else {
                    entries.removeAll {
                        sameHead($0)
                            && $0.record.sinceSeq == delta.sinceSeq
                            && !$0.record.resyncRequired
                    }
                    entries.append(newEntry)
                }
                entries.sort {
                    if $0.record.headSeq != $1.record.headSeq { return $0.record.headSeq < $1.record.headSeq }
                    return $0.record.sinceSeq < $1.record.sinceSeq
                }
                while entries.count > self.maxEntries {
                    entries.removeFirst()
                }
                var totalBytes = entries.reduce(0) { $0 + $1.byteCount }
                while entries.count > 1 && totalBytes > self.maxTotalBytes {
                    totalBytes -= entries.removeFirst().byteCount
                }
                try self.saveStoredDeltas(entries, at: deltasURL)

                let cursorURL = dir.appendingPathComponent("cursor.json")
                var cur = (try? self.loadCodable(DeltaCursorState.self, at: cursorURL, maxBytes: 16 * 1024)) ?? DeltaCursorState()
                let cursorStoreUidRotated = Self.hasConflictingStoreUid(cur.storeUid, delta.storeUid)
                let anyStoreUidRotated = storeUidRotated || cursorStoreUidRotated
                let cursorSchemaRotated = cur.schemaVersion != nil
                    && delta.schemaVersion != nil
                    && cur.schemaVersion != delta.schemaVersion
                let cursorRevEpochRotated = cur.revEpoch != nil
                    && delta.revEpoch != nil
                    && cur.revEpoch != delta.revEpoch
                let cursorFenceRotated = cursorSchemaRotated || cursorRevEpochRotated
                let advance = delta.nextSince ?? delta.headSeq
                if delta.resyncRequired {
                    cur.sinceSeq = anyStoreUidRotated ? delta.headSeq : max(cur.sinceSeq, delta.headSeq)
                } else if anyStoreUidRotated {
                    cur.sinceSeq = advance
                } else {
                    cur.sinceSeq = max(cur.sinceSeq, advance)
                }
                if delta.resyncRequired || anyStoreUidRotated || fenceRotated || cursorFenceRotated {
                    cur.revEpoch = delta.revEpoch
                    cur.aclEpoch = delta.aclEpoch
                    cur.viewerScope = delta.viewerScope
                } else {
                    if let revEpoch = delta.revEpoch { cur.revEpoch = revEpoch }
                    if let aclEpoch = delta.aclEpoch {
                        cur.aclEpoch = max(cur.aclEpoch ?? 0, aclEpoch)
                    }
                    if let viewerScope = delta.viewerScope { cur.viewerScope = viewerScope }
                }
                if let storeUid = delta.storeUid { cur.storeUid = storeUid }
                if anyStoreUidRotated {
                    cur.schemaVersion = delta.schemaVersion
                } else if let schemaVersion = delta.schemaVersion {
                    cur.schemaVersion = schemaVersion
                }
                cur.etag = etag
                cur.etagKey = etagKey
                cur.lastFetchAtMs = nowMs
                cur.lastSuccessAtMs = nowMs
                cur.storeId = delta.storeId
                try self.saveCodable(cur, at: cursorURL)
                return true
            }
        }
        if requireProfileInstanceId != nil || requireProfilePrincipalHash != nil || requireProfileDeviceId != nil {
            // Strict lock order: meta -> p-<pairingId>, matching wipePairing.
            return try withLock(name: "meta") {
                guard try hasMatchingProfileLocked(
                    canonical: canonical,
                    instanceId: requireProfileInstanceId,
                    principalHash: requireProfilePrincipalHash,
                    deviceId: requireProfileDeviceId
                ) else {
                    return false
                }
                return try write()
            }
        }
        return try write()
    }

    public func peekStagedDeltas(
        forPairingId pairingId: String,
        expectedInstanceId: String,
        expectedPrincipalHash: String,
        expectedDeviceId: String? = nil,
        nowMs: Int64
    ) throws -> [StagedDeltaRecord] {
        guard PrincipalHash.isValid(expectedPrincipalHash) else { return [] }
        if let expectedDeviceId, expectedDeviceId.isEmpty { return [] }
        let canonical = try canonicalPairingId(pairingId)
        return try withPairingLock(canonical) {
            let dir = try pairingDirectory(for: canonical)
            let entries = loadStoredDeltas(at: dir.appendingPathComponent("deltas.json"))
            return entries.compactMap { entry in
                guard !isExpired(stagedAtMs: entry.stagedAtMs, nowMs: nowMs),
                      Self.matchesOwner(
                          entry,
                          instanceId: expectedInstanceId,
                          principalHash: expectedPrincipalHash,
                          deviceId: expectedDeviceId
                      ) else {
                    return nil
                }
                return entry.record
            }
        }
    }

    public func drainStagedDeltas(
        forPairingId pairingId: String,
        expectedInstanceId: String,
        expectedPrincipalHash: String,
        expectedDeviceId: String? = nil,
        maxReplyBytes: Int = ImpromptuConstants.maxStagedDeltaReplyBytes,
        nowMs: Int64
    ) throws -> [StagedDeltaRecord] {
        guard PrincipalHash.isValid(expectedPrincipalHash) else { return [] }
        if let expectedDeviceId, expectedDeviceId.isEmpty { return [] }
        let canonical = try canonicalPairingId(pairingId)
        // Outer ImpHost reply wraps the array as `{"deltas":[...]}` (13 bytes + 1 byte comma per extra item).
        let wrapperBytes = 13
        let recordDepthLimit = max(1, ImpromptuConstants.maxEnvelopeDepth - 2)
        guard maxReplyBytes > wrapperBytes else { return [] }
        return try withPairingLock(canonical) {
            let dir = try pairingDirectory(for: canonical)
            let deltasURL = dir.appendingPathComponent("deltas.json")
            let raw = loadStoredDeltas(at: deltasURL)
            guard !raw.isEmpty else { return [] }
            let live = raw.filter { !isExpired(stagedAtMs: $0.stagedAtMs, nowMs: nowMs) }
            var drained: [StagedDeltaRecord] = []
            var remaining: [StoredDeltaEntry] = []
            var usedBytes = wrapperBytes
            var budgetExhausted = false
            for entry in live {
                let matches = Self.matchesOwner(
                    entry,
                    instanceId: expectedInstanceId,
                    principalHash: expectedPrincipalHash,
                    deviceId: expectedDeviceId
                )
                guard matches else {
                    remaining.append(entry)
                    continue
                }
                if budgetExhausted {
                    remaining.append(entry)
                    continue
                }
                var candidate = entry.record
                let singleMax = maxReplyBytes - wrapperBytes
                var candidateBytes: Int?
                let primaryJSON = candidate.toJSONValue()
                if (try? primaryJSON.validate(maxBytes: singleMax, maxDepth: recordDepthLimit, rejectTier1Keys: true)) != nil,
                   let data = try? primaryJSON.encodeData() {
                    candidateBytes = data.count
                } else if candidate.hasStagedSync {
                    // Drop only the offending staged-sync attachment while preserving base delta & badges.
                    let stripped = candidate.withoutStagedSync()
                    let strippedJSON = stripped.toJSONValue()
                    if (try? strippedJSON.validate(maxBytes: singleMax, maxDepth: recordDepthLimit, rejectTier1Keys: true)) != nil,
                       let data = try? strippedJSON.encodeData() {
                        candidate = stripped
                        candidateBytes = data.count
                    }
                }
                guard let size = candidateBytes else {
                    // Drop corrupt/oversized entry rather than failing reply validation forever.
                    continue
                }
                let sep = drained.isEmpty ? 0 : 1
                if usedBytes + sep + size <= maxReplyBytes {
                    drained.append(candidate)
                    usedBytes += sep + size
                } else {
                    remaining.append(entry)
                    budgetExhausted = true
                }
            }
            if remaining.isEmpty {
                try? fileManager.removeItem(at: deltasURL)
            } else if remaining.count != raw.count {
                try saveStoredDeltas(remaining, at: deltasURL)
            }
            return drained
        }
    }

    public func clearStagedDeltas(
        forPairingId pairingId: String,
        storeId: String? = nil,
        resetCursor: Bool = false
    ) throws {
        let canonical = try canonicalPairingId(pairingId)
        if let storeId, !Identifiers.isValidSpaceId(storeId) {
            throw BackgroundCacheError.invalidStoreId(storeId)
        }
        try withPairingLock(canonical) {
            bumpClearGeneration(forCanonical: canonical)
            let dir = try pairingDirectory(for: canonical)
            let deltasURL = dir.appendingPathComponent("deltas.json")
            let cursorURL = dir.appendingPathComponent("cursor.json")
            guard let storeId else {
                try? fileManager.removeItem(at: deltasURL)
                if resetCursor {
                    try? fileManager.removeItem(at: cursorURL)
                }
                return
            }
            if fileManager.fileExists(atPath: deltasURL.path) {
                let loaded = loadStoredDeltasWithRawCount(at: deltasURL)
                let remaining = loaded.entries.filter { $0.record.storeId.lowercased() != storeId }
                if remaining.isEmpty {
                    try? fileManager.removeItem(at: deltasURL)
                } else if remaining.count != loaded.rawCount {
                    try saveStoredDeltas(remaining, at: deltasURL)
                }
            }
            if resetCursor, fileManager.fileExists(atPath: cursorURL.path) {
                if let cur = try? loadCodable(DeltaCursorState.self, at: cursorURL, maxBytes: 16 * 1024) {
                    if cur.storeId.lowercased() == storeId {
                        try? fileManager.removeItem(at: cursorURL)
                    }
                } else {
                    try? fileManager.removeItem(at: cursorURL)
                }
            }
        }
    }

    /// Atomically removes a pairing's profile, badge, scheduler entry, and entire
    /// per-`pairing_id` directory (staged deltas, cursor, and outbox).
    @discardableResult
    public func wipePairing(_ pairingId: String) throws -> Int {
        let canonical = try canonicalPairingId(pairingId)
        return try withLock(name: "meta") {
            if var profiles = try? loadCodable([String: PairingBackgroundProfile].self, at: profilesURL, maxBytes: 256 * 1024),
               profiles.removeValue(forKey: canonical) != nil {
                try saveCodable(profiles, at: profilesURL)
            }
            if var sched = try? loadCodable(BackgroundRefreshScheduler.self, at: schedulerURL, maxBytes: 128 * 1024) {
                sched.removePairing(canonical)
                try saveCodable(sched, at: schedulerURL)
            }
            var badges = (try? loadCodable([String: PairingBadgeEntry].self, at: badgesURL, maxBytes: 64 * 1024)) ?? [:]
            if badges.removeValue(forKey: canonical) != nil {
                try saveCodable(badges, at: badgesURL)
            }
            try withPairingLock(canonical) {
                bumpClearGeneration(forCanonical: canonical)
                let dir = pairingsURL.appendingPathComponent(canonical, isDirectory: true)
                if fileManager.fileExists(atPath: dir.path) {
                    try fileManager.removeItem(at: dir)
                }
            }
            return Self.sumBadges(badges)
        }
    }

    // MARK: - Internal Coordinated I/O Helpers

    func withPairingLock<T>(_ canonicalPairingId: String, _ body: () throws -> T) throws -> T {
        try withLock(name: "p-\(canonicalPairingId)", body)
    }

    func ensureDirectory(_ url: URL) throws {
        try rejectSymlink(url)
        var attrs: [FileAttributeKey: Any]?
        #if os(iOS)
        attrs = [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        #endif
        do {
            try fileManager.createDirectory(at: url, withIntermediateDirectories: true, attributes: attrs)
        } catch {
            throw BackgroundCacheError.classify(error)
        }
    }

    func atomicWrite(_ data: Data, to url: URL) throws {
        let parent = url.deletingLastPathComponent()
        try ensureDirectory(parent)
        try rejectSymlink(url)
        let tmp = parent.appendingPathComponent(".\(url.lastPathComponent).\(UUID().uuidString).tmp")
        var options: Data.WritingOptions = []
        #if os(iOS)
        options.insert(.completeFileProtectionUntilFirstUserAuthentication)
        #endif
        do {
            try data.write(to: tmp, options: options)
            if fileManager.fileExists(atPath: url.path) {
                _ = try fileManager.replaceItemAt(url, withItemAt: tmp)
            } else {
                try fileManager.moveItem(at: tmp, to: url)
            }
        } catch {
            try? fileManager.removeItem(at: tmp)
            throw BackgroundCacheError.classify(error)
        }
    }

    func readBounded(at url: URL, maxBytes: Int) throws -> Data? {
        try rejectSymlink(url)
        guard fileManager.fileExists(atPath: url.path) else { return nil }
        do {
            let attrs = try fileManager.attributesOfItem(atPath: url.path)
            if let size = attrs[.size] as? NSNumber, size.intValue > maxBytes {
                throw BackgroundCacheError.deltaTooLarge(maxBytes)
            }
            let data = try Data(contentsOf: url)
            guard data.count <= maxBytes else {
                throw BackgroundCacheError.deltaTooLarge(maxBytes)
            }
            return data
        } catch {
            throw BackgroundCacheError.classify(error)
        }
    }

    func loadCodable<T: Decodable>(_ type: T.Type, at url: URL, maxBytes: Int) throws -> T? {
        guard let data = try readBounded(at: url, maxBytes: maxBytes) else { return nil }
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw BackgroundCacheError.ioFailure("corrupt JSON at \(url.lastPathComponent)")
        }
    }

    func saveCodable<T: Encodable>(_ value: T, at url: URL) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let data: Data
        do {
            data = try encoder.encode(value)
        } catch {
            throw BackgroundCacheError.ioFailure("encode failed for \(url.lastPathComponent)")
        }
        try atomicWrite(data, to: url)
    }

    private func canonicalPairingId(_ raw: String) throws -> String {
        guard let parsed = Identifiers.parsePairingId(raw) else {
            throw BackgroundCacheError.invalidPairingId(raw)
        }
        return parsed.canonical
    }

    private func isExpired(stagedAtMs: Int64, nowMs: Int64) -> Bool {
        nowMs > stagedAtMs && (nowMs - stagedAtMs) > ttlMs
    }

    private func loadStoredDeltas(at url: URL) -> [StoredDeltaEntry] {
        loadStoredDeltasWithRawCount(at: url).entries
    }

    private func loadStoredDeltasWithRawCount(at url: URL) -> (entries: [StoredDeltaEntry], rawCount: Int) {
        let cap = maxTotalBytes + 64 * 1024
        guard let data = try? readBounded(at: url, maxBytes: cap),
              let json = try? JSONValue.parse(data: data, maxBytes: cap, rejectTier1Keys: true),
              let arr = json.arrayValue else {
            return ([], 0)
        }
        let entries: [StoredDeltaEntry] = arr.compactMap { item in
            guard let obj = item.objectValue,
                  let stagedAt = obj["stagedAtMs"]?.safeInt64Value,
                  let recVal = obj["record"],
                  let rec = try? StagedDeltaRecord.fromJSONValue(recVal, fallbackTsMs: stagedAt) else {
                return nil
            }
            let ownerPH: String
            if let rawOwner = obj["ownerPrincipalHash"] {
                guard let str = rawOwner.stringValue, PrincipalHash.isValid(str) else {
                    return nil
                }
                ownerPH = str
            } else {
                ownerPH = rec.principalHash
            }
            let ownerDeviceId: String?
            if let rawDevice = obj["ownerDeviceId"] {
                guard let str = rawDevice.stringValue, !str.isEmpty, str.utf8.count <= 128 else {
                    return nil
                }
                ownerDeviceId = str
            } else {
                ownerDeviceId = nil
            }
            let bytes = obj["byteCount"]?.safeInt64Value.map { Int(max(0, $0)) }
                ?? ((try? recVal.encodeData().count) ?? 0)
            return StoredDeltaEntry(
                stagedAtMs: stagedAt,
                byteCount: bytes,
                ownerPrincipalHash: ownerPH,
                ownerDeviceId: ownerDeviceId,
                record: rec
            )
        }
        return (entries, arr.count)
    }

    private func saveStoredDeltas(_ entries: [StoredDeltaEntry], at url: URL) throws {
        let payload = JSONValue.array(entries.map { entry in
            var obj: [String: JSONValue] = [
                "stagedAtMs": .int(entry.stagedAtMs),
                "byteCount": .int(Int64(entry.byteCount)),
                "ownerPrincipalHash": .string(entry.ownerPrincipalHash),
                "record": entry.record.toJSONValue(),
            ]
            if let ownerDeviceId = entry.ownerDeviceId {
                obj["ownerDeviceId"] = .string(ownerDeviceId)
            }
            return .object(obj)
        })
        let data: Data
        do {
            data = try payload.encodeData()
        } catch {
            throw BackgroundCacheError.ioFailure("failed to encode staged deltas")
        }
        try atomicWrite(data, to: url)
    }

    private func rejectSymlink(_ url: URL) throws {
        #if canImport(Darwin) || canImport(Glibc)
        var st = stat()
        if url.path.withCString({ lstat($0, &st) }) == 0,
           (st.st_mode & S_IFMT) == S_IFLNK {
            throw BackgroundCacheError.symlinkRejected
        }
        #endif
    }

    private func withLock<T>(name: String, _ body: () throws -> T) throws -> T {
        try ensureDirectory(locksURL)
        let lockURL = locksURL.appendingPathComponent("\(name).lock")
        try rejectSymlink(lockURL)
        let mutex = SharedFileLockRegistry.shared.mutex(for: lockURL.path)
        mutex.lock()
        defer { mutex.unlock() }

        #if canImport(Darwin) || canImport(Glibc)
        let fd = lockURL.path.withCString { open($0, O_CREAT | O_RDWR | O_NOFOLLOW, 0o600) }
        guard fd >= 0 else {
            let err = errno
            if err == EPERM || err == EACCES {
                throw BackgroundCacheError.lockedBeforeFirstUnlock
            }
            throw BackgroundCacheError.ioFailure("open lock failed (errno \(err))")
        }
        defer { close(fd) }
        while flock(fd, LOCK_EX) != 0 {
            if errno == EINTR { continue }
            throw BackgroundCacheError.ioFailure("flock failed (errno \(errno))")
        }
        defer { _ = flock(fd, LOCK_UN) }
        #endif
        return try body()
    }
}
