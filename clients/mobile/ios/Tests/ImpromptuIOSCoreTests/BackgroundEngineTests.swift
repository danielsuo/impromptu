import Foundation
#if canImport(CryptoKit)
import CryptoKit
#endif
#if canImport(JavaScriptCore)
import JavaScriptCore
#endif
import XCTest
@testable import ImpromptuIOSCore

private final class BGTestClock: @unchecked Sendable {
    private let lock = NSLock()
    private var currentMs: Int64

    init(_ startMs: Int64 = 1_798_000_000_000) {
        self.currentMs = startMs
    }

    func now() -> Int64 {
        lock.lock()
        defer { lock.unlock() }
        return currentMs
    }

    func advance(ms: Int64) {
        lock.lock()
        currentMs += ms
        lock.unlock()
    }
}

private final class BGTestHTTPTransport: HTTPTransport, @unchecked Sendable {
    typealias Handler = @Sendable (HTTPRequest) throws -> HTTPResponse

    private let lock = NSLock()
    private var recorded: [HTTPRequest] = []
    private var handler: Handler

    init(handler: @escaping Handler) {
        self.handler = handler
    }

    func setHandler(_ handler: @escaping Handler) {
        lock.lock()
        self.handler = handler
        lock.unlock()
    }

    func requests() -> [HTTPRequest] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        let active = lock.withLock {
            recorded.append(request)
            return handler
        }
        return try active(request)
    }
}

private final class BGTestUploadDispatcher: BackgroundUploadDispatching, @unchecked Sendable {
    typealias Handler = @Sendable (BackgroundUploadRequest, Data) async throws -> BackgroundUploadResult

    private let lock = NSLock()
    private var uploads: [(request: BackgroundUploadRequest, body: Data)] = []
    private var cancelled: [(pairingId: String, sessionId: String, reattach: Bool)] = []
    private var handler: Handler

    init(handler: @escaping Handler) {
        self.handler = handler
    }

    func setHandler(_ handler: @escaping Handler) {
        lock.lock()
        self.handler = handler
        lock.unlock()
    }

    func recordedUploads() -> [(request: BackgroundUploadRequest, body: Data)] {
        lock.lock()
        defer { lock.unlock() }
        return uploads
    }

    func cancelledSessions() -> [(pairingId: String, sessionId: String, reattach: Bool)] {
        lock.lock()
        defer { lock.unlock() }
        return cancelled
    }

    func enqueueUpload(_ request: BackgroundUploadRequest) async throws -> BackgroundUploadResult {
        let body = try Data(contentsOf: request.fileURL)
        let active = lock.withLock {
            uploads.append((request, body))
            return handler
        }
        return try await active(request, body)
    }

    func cancelAll(pairingId: String, sessionIdentifier: String, reattachIfNeeded: Bool) async {
        lock.withLock {
            cancelled.append((pairingId, sessionIdentifier, reattachIfNeeded))
        }
    }
}

private final class BGTestLiveActivityDriver: LiveActivityDriving, @unchecked Sendable {
    private let lock = NSLock()
    private var nextId = 1
    private var startedIds: [String] = []
    private var endedIds: [String] = []

    func isSupported() -> Bool { true }
    func areActivitiesEnabled() -> Bool { true }

    func start(
        attributes _: ImpromptuActivityAttributes,
        state _: ImpromptuActivityAttributes.ContentState,
        staleDate _: Date?,
        relevanceScore _: Double
    ) async throws -> String {
        lock.withLock {
            let id = "act-\(nextId)"
            nextId += 1
            startedIds.append(id)
            return id
        }
    }

    func update(
        activityId: String,
        state _: ImpromptuActivityAttributes.ContentState,
        staleDate _: Date?,
        relevanceScore _: Double
    ) async -> Bool {
        lock.withLock {
            startedIds.contains(activityId) && !endedIds.contains(activityId)
        }
    }

    func end(
        activityId: String,
        finalState _: ImpromptuActivityAttributes.ContentState?,
        dismissal _: LiveActivityDismissal
    ) async {
        lock.withLock {
            endedIds.append(activityId)
        }
    }

    func endAllStale(excludingActivityId _: String?) async {}

    func lastStartedId() -> String? {
        lock.lock()
        defer { lock.unlock() }
        return startedIds.last
    }
}

private final class BGEventBox<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [T] = []

    func append(_ value: T) {
        lock.lock()
        values.append(value)
        lock.unlock()
    }

    func snapshot() -> [T] {
        lock.lock()
        defer { lock.unlock() }
        return values
    }
}

private final class BGTestPartitionManager: WebDataPartitionManaging, @unchecked Sendable {
    func detachAndDeallocateWebView(pairingId _: String) async {}
    func clearHTTPCache(uuid _: UUID) async {}
    func removeDataStore(uuid _: UUID) async throws {}
    func removeAllWebsiteData(uuid _: UUID) async {}
}

final class BackgroundEngineTests: XCTestCase {
    private let pairingA = "11111111-1111-4111-8111-111111111111"
    private let pairingB = "22222222-2222-4222-8222-222222222222"
    private let apnsTokenA = String(repeating: "ab", count: 32)
    private let apnsTokenB = String(repeating: "cd", count: 32)
    private let laToken1 = String(repeating: "12", count: 32)
    private let laToken2 = String(repeating: "34", count: 32)
    private let relayURL = "https://push.impromptu.suo.is"

    private func makeTempDir() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("imp-bg-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock {
            try? FileManager.default.removeItem(at: dir)
        }
        return dir
    }

    private func hexData(_ hex: String) throws -> Data {
        var out = Data()
        out.reserveCapacity(hex.count / 2)
        var idx = hex.startIndex
        while idx < hex.endIndex {
            let next = hex.index(idx, offsetBy: 2)
            guard let byte = UInt8(hex[idx..<next], radix: 16) else {
                throw NSError(domain: "hex", code: 1)
            }
            out.append(byte)
            idx = next
        }
        return out
    }

    private func makeInstance(
        pairingId: String,
        instanceId: String,
        baseURL: String,
        alias: String
    ) -> SavedInstance {
        SavedInstance(
            pairingId: pairingId,
            instanceId: instanceId,
            baseURL: baseURL,
            displayName: "Server \(instanceId)",
            alias: alias,
            handshake: CachedHandshake(
                protocolVersion: 1,
                minProtocolVersion: 1,
                uiVersion: "1.0.0",
                authModes: ["device_pair"],
                capabilities: ["push.relay_e2ee_v1", "push.relay_wake_v1"]
            )
        )
    }

    private func makeCredentials(
        pairingId: String,
        instanceId: String,
        serverURL: NormalizedServerURL,
        deviceId: String,
        principal: String = "human:alice",
        accessToken: String = "acc_1",
        refreshToken: String = "ref_1",
        nowMs: Int64
    ) -> PairingCredentials {
        PairingCredentials(
            pairingId: pairingId,
            origin: serverURL.origin.serialized,
            basePath: serverURL.basePath,
            instanceId: instanceId,
            deviceId: deviceId,
            principal: principal,
            scopes: ["owner"],
            accessToken: accessToken,
            accessExpiresAtMs: nowMs + 900_000,
            refreshToken: refreshToken,
            refreshExpiresAtMs: nowMs + 86_400_000
        )
    }

    private func makeDeltaJSON(
        instanceId: String,
        sinceSeq: Int64,
        headSeq: Int64,
        unread: Int = 2,
        waiting: Int = 1,
        decide: Int = 0,
        resyncRequired: Bool = false,
        hasMore: Bool = false,
        nextSince: Int64? = nil,
        messageBody: String? = "Please review the release checklist.",
        principalHash: JSONValue? = nil,
        camelPrincipalHash: JSONValue? = nil,
        storeId: String = "default",
        storeUid: String? = nil
    ) throws -> Data {
        var messages: [JSONValue] = []
        if let messageBody {
            messages.append(.object([
                "id": .string("msg-\(headSeq)"),
                "channel": .string("main"),
                "thread_id": .string("thr-\(headSeq)"),
                "author": .string("lead"),
                "body": .string(messageBody),
                "mentions_viewer": .bool(true),
                "seq": .int(headSeq),
                "created_at": .int(1_798_000_000_000),
            ]))
        }
        var obj: [String: JSONValue] = [
            "v": .int(1),
            "instance_id": .string(instanceId),
            "store_id": .string(storeId),
            "store_uid": .string(storeUid ?? "uid-\(instanceId)"),
            "schema_version": .int(3),
            "since_seq": .int(sinceSeq),
            "head_seq": .int(headSeq),
            "events_floor_seq": .int(resyncRequired ? headSeq - 1 : 0),
            "next_since": .int(nextSince ?? headSeq),
            "has_more": .bool(hasMore),
            "truncated": .bool(false),
            "resync_required": .bool(resyncRequired),
            "badges": .object([
                "unread": .int(Int64(unread)),
                "mentions": .int(1),
                "waiting": .int(Int64(waiting)),
                "decide": .int(Int64(decide)),
            ]),
            "messages": .array(messages),
            "threads": .array([]),
            "inbox": .array([]),
            "brief": .array([]),
        ]
        if let principalHash { obj["principal_hash"] = principalHash }
        if let camelPrincipalHash { obj["principalHash"] = camelPrincipalHash }
        return try JSONValue.object(obj).encodeData()
    }

    func testRFC9180HPKECrossLanguageVectorAndAADBinding() throws {
        #if canImport(CryptoKit)
        // Exact RFC 9180 Base P-256 / HKDF-SHA256 / AES-256-GCM vector from clients/web/tests/push_api_test.rs.
        let info = try hexData("4f6465206f6e2061204772656369616e2055726e")
        let enc = try hexData(
            "04c06b4f6bebc7bb495cb797ab753f911aff80aefb86fd8b6fcc35525f3ab5f03e"
                + "0b21bd31a86c6048af3cb2d98e0d3bf01da5cc4c39ff5370d331a4f1f7d5a4e0"
        )
        let skR = try hexData("317f915db7bc629c48fe765587897e01e282d3e8445f79f27f65d031a88082b2")
        let pkR = try hexData(
            "04abc7e49a4c6b3566d77d0304addc6ed0e98512ffccf505e6a8e3eb25c685136f"
                + "853148544876de76c0f2ef99cdc3a05ccf5ded7860c7c021238f9e2073d2356c"
        )
        let aad = try hexData("436f756e742d30")
        let expectedPT = try hexData("4265617574792069732074727574682c20747275746820626561757479")
        let ct = try hexData(
            "58c61a45059d0c5704560e9d88b564a8b63f1364b8d1fcb3c4c6ddc1d291742465e902cd216f8908da49f8f96f"
        )

        XCTAssertEqual(try PushCrypto.publicKey(fromPrivateKey: skR), pkR)
        let opened = try PushCrypto.openBase(
            privateKey: skR,
            enc: enc,
            info: info,
            aad: aad,
            ciphertext: ct
        )
        XCTAssertEqual(opened, expectedPT)

        var tampered = ct
        tampered[tampered.count - 1] ^= 0x01
        XCTAssertThrowsError(try PushCrypto.openBase(
            privateKey: skR,
            enc: enc,
            info: info,
            aad: aad,
            ciphertext: tampered
        ))
        XCTAssertThrowsError(try PushCrypto.openBase(
            privateKey: skR,
            enc: enc,
            info: Data("wrong-info".utf8),
            aad: aad,
            ciphertext: ct
        ))

        let pushAAD = PushCrypto.buildAAD(routeId: "rt_1", instanceId: "inst_abc", msgId: "msg_1")
        XCTAssertEqual(pushAAD, Data("rt_1\0inst_abc\0msg_1".utf8))
        let sealed = try PushCrypto.sealBase(
            publicKey: pkR,
            info: PushCrypto.pushInfo,
            aad: pushAAD,
            plaintext: Data("hello".utf8)
        )
        XCTAssertEqual(sealed.enc.count, 65)
        XCTAssertEqual(sealed.enc.first, 0x04)
        XCTAssertEqual(
            try PushCrypto.openBase(
                privateKey: skR,
                enc: sealed.enc,
                info: PushCrypto.pushInfo,
                aad: pushAAD,
                ciphertext: sealed.ct
            ),
            Data("hello".utf8)
        )
        let wrongAAD = PushCrypto.buildAAD(routeId: "rt_2", instanceId: "inst_abc", msgId: "msg_1")
        XCTAssertThrowsError(try PushCrypto.openBase(
            privateKey: skR,
            enc: sealed.enc,
            info: PushCrypto.pushInfo,
            aad: wrongAAD,
            ciphertext: sealed.ct
        ))

        XCTAssertTrue(PushCrypto.constantTimeEqual(Data(repeating: 0x5A, count: 16), Data(repeating: 0x5A, count: 16)))
        XCTAssertFalse(PushCrypto.constantTimeEqual(Data(repeating: 0x5A, count: 16), Data(repeating: 0x5B, count: 16)))
        XCTAssertFalse(PushCrypto.constantTimeEqual(Data(repeating: 0x5A, count: 16), Data(repeating: 0x5A, count: 15)))
        #else
        throw XCTSkip("CryptoKit unavailable on this host")
        #endif
    }

    func testRelayURLAndEnvironmentDetection() throws {
        XCTAssertEqual(try PushRelayURL.normalize("https://push.impromptu.suo.is/"), "https://push.impromptu.suo.is")
        XCTAssertEqual(try PushRelayURL.normalize("https://relay.example.com/sub/"), "https://relay.example.com/sub")
        XCTAssertThrowsError(try PushRelayURL.normalize("http://push.impromptu.suo.is"))
        XCTAssertThrowsError(try PushRelayURL.normalize("https://user:pass@relay.example.com"))
        XCTAssertThrowsError(try PushRelayURL.normalize("https://relay.example.com/?a=1"))
        XCTAssertThrowsError(try PushRelayURL.normalize("https://relay.example.com/a//b"))
        XCTAssertThrowsError(try PushRelayURL.normalize("https://relay.example.com/a/../b"))
        XCTAssertThrowsError(try PushRelayURL.normalize("https://127.0.0.1"))
        XCTAssertThrowsError(try PushRelayURL.normalize("https://169.254.169.254"))
        XCTAssertEqual(
            try PushRelayURL.normalize("http://127.0.0.1:8080/", allowLoopbackHTTP: true),
            "http://127.0.0.1:8080"
        )

        let prodProvision = Data("""
        \0\0<?xml version="1.0" encoding="UTF-8"?>
        <plist version="1.0"><dict><key>Entitlements</key><dict>
        <key>aps-environment</key><string>production</string>
        </dict></dict></plist>\0\0
        """.utf8)
        let devProvision = Data("""
        <?xml version="1.0" encoding="UTF-8"?>
        <plist version="1.0"><dict><key>Entitlements</key><dict>
        <key>aps-environment</key><string>development</string>
        </dict></dict></plist>
        """.utf8)
        XCTAssertEqual(PushEnvironment.detect(mobileProvisionData: prodProvision, isDebugBuild: true), .prod)
        XCTAssertEqual(PushEnvironment.detect(mobileProvisionData: devProvision, isDebugBuild: false), .sandbox)
        XCTAssertEqual(PushEnvironment.detect(mobileProvisionData: nil, isDebugBuild: true), .sandbox)
        XCTAssertEqual(PushEnvironment.detect(mobileProvisionData: nil, isDebugBuild: false), .prod)
    }

    func testPerPairingRegistrationIsolationRotationWakeAndDisconnectWipe() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let pushStore = InMemoryPushCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let serverB = try NormalizedServerURL.parse("https://b.example.com/imp")
        let instA = makeInstance(pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, alias: "Home Lab")
        let instB = makeInstance(pairingId: pairingB, instanceId: "inst_b", baseURL: serverB.baseURLString, alias: "Work")
        let credsA = makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", accessToken: "acc_a", nowMs: clock.now())
        let credsB = makeCredentials(pairingId: pairingB, instanceId: "inst_b", serverURL: serverB, deviceId: "dev_b", accessToken: "acc_b", nowMs: clock.now())
        try credStore.save(credsA)
        try credStore.save(credsB)

        let counter = BGEventBox<Int>()
        let transport = BGTestHTTPTransport { req in
            let path = req.url.path
            if path == "/v1/register" {
                counter.append(1)
                let n = counter.snapshot().count
                let body = try JSONValue.object([
                    "relay_token": .string("k1.tok_\(n)"),
                    "route_id": .string("rt_\(n)"),
                    "revoke_secret": .string("rev_\(n)"),
                    "expires_at": .int(clock.now() + 30 * 86_400_000),
                ]).encodeData()
                return HTTPResponse(statusCode: 200, body: body)
            }
            if path == "/v1/revoke" {
                return HTTPResponse(statusCode: 200, body: Data("{\"ok\":true}".utf8))
            }
            if path.hasSuffix("/api/push/subscriptions/dev_a") || path.hasSuffix("/api/push/subscriptions/dev_b") {
                if req.method == .put {
                    return HTTPResponse(statusCode: 200, body: Data("{\"id\":\"ok\",\"muted_channels\":[]}".utf8))
                }
                if req.method == .delete {
                    return HTTPResponse(statusCode: 200, body: Data("{\"ok\":true}".utf8))
                }
            }
            return HTTPResponse(statusCode: 404)
        }

        let api = ImpromptuAPIClient(transport: transport)
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: api,
            nowMs: { clock.now() }
        )
        let reg = PushRegistrationCoordinator(
            bundleIdentifier: "is.suo.impromptu",
            defaultRelayURL: relayURL,
            transport: transport,
            tokenProvider: tokens,
            pushStore: pushStore,
            cache: cache,
            nowMs: { clock.now() }
        )

        // Before enabling, authorized OS permission still reports .prompt for this pairing.
        let initialStatus = await reg.status(forPairingId: pairingA, authorization: .authorized, isSupported: true, isDemo: false)
        XCTAssertEqual(initialStatus, .prompt)
        let demoStatus = await reg.status(forPairingId: pairingA, authorization: .authorized, isSupported: true, isDemo: true)
        XCTAssertEqual(demoStatus, .unsupported)

        let metaA = try await reg.enable(
            pairingId: pairingA,
            instance: instA,
            serverURL: serverA,
            mode: .e2ee,
            apnsTokenHex: apnsTokenA,
            env: .prod
        )
        let metaB = try await reg.enable(
            pairingId: pairingB,
            instance: instB,
            serverURL: serverB,
            mode: .wake,
            apnsTokenHex: apnsTokenA,
            env: .prod
        )
        XCTAssertTrue(metaA.enabled)
        XCTAssertEqual(metaA.mode, .e2ee)
        XCTAssertEqual(metaB.mode, .wake)
        XCTAssertNotEqual(metaA.routeId, metaB.routeId)

        let enabledStatus = await reg.status(forPairingId: pairingA, authorization: .authorized, isSupported: true, isDemo: false)
        XCTAssertEqual(enabledStatus, .granted)

        let storedA = try XCTUnwrap(try pushStore.load(pairingId: pairingA))
        let storedB = try XCTUnwrap(try pushStore.load(pairingId: pairingB))
        XCTAssertNotEqual(storedA.privateKeyB64URL, storedB.privateKeyB64URL)
        XCTAssertNotEqual(storedA.publicKeyB64URL, storedB.publicKeyB64URL)
        XCTAssertNotEqual(storedA.senderTagB64URL, storedB.senderTagB64URL)
        XCTAssertNotEqual(storedA.route.relayToken, storedB.route.relayToken)

        // Verify wake PUT strictly omits enc_alg, enc_pubkey, and sender_tag (BG-1 contract).
        let putB = try XCTUnwrap(transport.requests().first { $0.method == .put && $0.url.path == "/imp/api/push/subscriptions/dev_b" })
        let putBJSON = try XCTUnwrap(try JSONValue.parse(data: try XCTUnwrap(putB.body)).objectValue)
        XCTAssertEqual(putBJSON["transport"]?.stringValue, "relay")
        XCTAssertEqual(putBJSON["mode"]?.stringValue, "wake")
        XCTAssertNil(putBJSON["enc_alg"])
        XCTAssertNil(putBJSON["enc_pubkey"])
        XCTAssertNil(putBJSON["sender_tag"])
        XCTAssertEqual(putB.headers["Authorization"], "Bearer acc_b")

        // Verify e2ee PUT includes exact algorithm, 65B pubkey, 16B sender_tag, and silent_enabled.
        let putA = try XCTUnwrap(transport.requests().first { $0.method == .put && $0.url.path == "/api/push/subscriptions/dev_a" })
        let putAJSON = try XCTUnwrap(try JSONValue.parse(data: try XCTUnwrap(putA.body)).objectValue)
        XCTAssertEqual(putAJSON["enc_alg"]?.stringValue, "hpke-p256-hkdf-sha256-aes256gcm")
        XCTAssertEqual(putAJSON["silent_enabled"]?.boolValue, true)
        XCTAssertEqual(try Base64URL.decode(try XCTUnwrap(putAJSON["enc_pubkey"]?.stringValue)).count, 65)
        XCTAssertEqual(try Base64URL.decode(try XCTUnwrap(putAJSON["sender_tag"]?.stringValue)).count, 16)
        XCTAssertEqual(putA.headers["Authorization"], "Bearer acc_a")

        // No rotation needed at day 10; rotates at day 24 (within 7d leeway of 30d TTL) and revokes old route.
        clock.advance(ms: 10 * 86_400_000)
        let noRot = try await reg.rotateIfNeeded(
            pairingId: pairingA,
            instance: instA,
            serverURL: serverA,
            apnsTokenHex: apnsTokenA,
            env: .prod
        )
        XCTAssertNil(noRot)

        clock.advance(ms: 14 * 86_400_000)
        let freshCredsA = makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", accessToken: "acc_a2", nowMs: clock.now())
        try credStore.save(freshCredsA)
        let rotated = try await reg.rotateIfNeeded(
            pairingId: pairingA,
            instance: instA,
            serverURL: serverA,
            apnsTokenHex: apnsTokenA,
            env: .prod
        )
        XCTAssertEqual(rotated?.routeId, "rt_3")

        // Attach a relay-sealed Live Activity token to pairing A.
        try await reg.updateLiveActivityToken(
            pairingId: pairingA,
            serverURL: serverA,
            rawTokenHex: laToken1,
            env: .prod
        )
        let withLA = try XCTUnwrap(try pushStore.load(pairingId: pairingA))
        XCTAssertEqual(withLA.liveActivityRoute?.relayToken, "k1.tok_4")

        // Stage deltas & badges for both A and B, then disconnect A.
        let ph = PrincipalHash.compute("human:alice")
        let dA = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 5, unread: 4, waiting: 1),
            expectedInstanceId: "inst_a",
            principalHash: ph,
            nowMs: clock.now()
        )
        let dB = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_b", sinceSeq: 0, headSeq: 9, unread: 2, waiting: 0),
            expectedInstanceId: "inst_b",
            principalHash: ph,
            nowMs: clock.now()
        )
        try cache.stageDelta(dA, forPairingId: pairingA, etag: "W/\"a5\"", etagKey: "k", nowMs: clock.now())
        try cache.stageDelta(dB, forPairingId: pairingB, etag: "W/\"b9\"", etagKey: "k", nowMs: clock.now())
        _ = try cache.setBadge(forPairingId: pairingA, badgeCount: 5, unreadCount: 4, nowMs: clock.now())
        let combinedBadge = try cache.setBadge(forPairingId: pairingB, badgeCount: 2, unreadCount: 2, nowMs: clock.now())
        XCTAssertEqual(combinedBadge, 7)

        let wipe = await reg.disconnectAndWipe(
            pairingId: pairingA,
            serverURL: serverA,
            credentials: freshCredsA,
            attemptRemote: true
        )
        XCTAssertTrue(wipe.subscriptionDeleted)
        XCTAssertTrue(wipe.relayRevoked)
        XCTAssertEqual(wipe.remainingTotalBadge, 2)
        XCTAssertNil(try pushStore.load(pairingId: pairingA))
        XCTAssertNil(try cache.profile(forRouteId: "rt_3"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: try cache.pairingDirectory(for: pairingA).path))
        XCTAssertNotNil(try pushStore.load(pairingId: pairingB))
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingB, expectedInstanceId: "inst_b", expectedPrincipalHash: ph, nowMs: clock.now()).count,
            1
        )
        // Both A's rotated route (tok_1), active route (tok_3), and Live Activity route (tok_4) were revoked.
        let revokedTokens = transport.requests()
            .filter { $0.url.path == "/v1/revoke" }
            .compactMap { $0.body }
            .compactMap { try? JSONValue.parse(data: $0).objectValue?["relay_token"]?.stringValue }
        XCTAssertEqual(Set(revokedTokens), Set(["k1.tok_1", "k1.tok_3", "k1.tok_4"]))
    }

    func testNSEE2EEOfflineWrongSenderTagTamperedBFUAndWakeOnlineOffline() async throws {
        #if canImport(CryptoKit)
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let pushStore = InMemoryPushCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let credsA = makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now())
        try credStore.save(credsA)

        let keyPair = try PushCrypto.generateKeyPair()
        let senderTag = try PushCrypto.generateSenderTag()
        let senderTagB64 = Base64URL.encode(senderTag)
        let pushCreds = PairingPushCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            deviceId: "dev_a",
            relayURL: relayURL,
            mode: .e2ee,
            privateKeyB64URL: Base64URL.encode(keyPair.privateKey),
            publicKeyB64URL: Base64URL.encode(keyPair.publicKey),
            senderTagB64URL: senderTagB64,
            route: RelayRouteCredential(
                relayToken: "k1.tok_a",
                routeId: "rt_a",
                revokeSecret: "rev_a",
                expiresAtMs: clock.now() + 86_400_000,
                pushTokenHex: apnsTokenA,
                env: .prod
            ),
            updatedAtMs: clock.now()
        )
        try pushStore.save(pushCreds)
        let ph = PrincipalHash.compute("human:alice")
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Home Lab",
            principalHash: ph,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .e2ee,
            pushEnabled: true,
            storeId: "default",
            updatedAtMs: clock.now()
        ))

        let transport = BGTestHTTPTransport { _ in
            throw HTTPTransportError.offline("Tailscale unreachable")
        }
        let api = ImpromptuAPIClient(transport: transport)
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: api, nowMs: { clock.now() })
        let fetcher = BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() })
        let processor = NotificationServiceProcessor(pushStore: pushStore, cache: cache, deltaFetcher: fetcher, nowMs: { clock.now() })

        func makeE2EEUserInfo(tag: String, msgId: String = "msg-1", tamper: Bool = false) throws -> [AnyHashable: Any] {
            let pt = try JSONValue.object([
                "v": .int(1),
                "sender_tag": .string(tag),
                "kind": .string("mention"),
                "title": .string("lead in #main"),
                "body": .string("Ready for review."),
                "route": .object([
                    "view": .string("chat"),
                    "channel": .string("main"),
                    "thread": .string("msg-01948b70"),
                ]),
                "seq": .int(42),
                "badge": .int(3),
                "ts_ms": .int(clock.now()),
            ]).encodeData()
            let aad = PushCrypto.buildAAD(routeId: "rt_a", instanceId: "inst_a", msgId: msgId)
            var sealed = try PushCrypto.sealBase(publicKey: keyPair.publicKey, info: PushCrypto.pushInfo, aad: aad, plaintext: pt)
            if tamper {
                sealed = PushSealedPayload(enc: sealed.enc, ct: {
                    var c = sealed.ct
                    c[0] ^= 0x80
                    return c
                }())
            }
            return [
                "aps": ["alert": ["title": "Impromptu", "body": "New activity"], "mutable-content": 1],
                "imp": [
                    "v": 1,
                    "mode": "e2ee",
                    "rid": "rt_a",
                    "mid": msgId,
                    "enc": Base64URL.encode(sealed.enc),
                    "ct": Base64URL.encode(sealed.ct),
                ],
            ]
        }

        // 1. E2EE decrypts cleanly offline when Tailscale is unreachable, showing local alias subtitle.
        let bestAttempts = BGEventBox<RenderedNotification>()
        let env = NetworkEnvironment(isSatisfied: true)
        let ok = await processor.process(userInfo: try makeE2EEUserInfo(tag: senderTagB64), environment: env) {
            bestAttempts.append($0)
        }
        XCTAssertEqual(ok.outcome, .decryptedE2EE)
        XCTAssertEqual(ok.title, "lead in #main")
        XCTAssertEqual(ok.subtitle, "Home Lab")
        XCTAssertEqual(ok.body, "Ready for review.")
        XCTAssertEqual(ok.badge, 3)
        XCTAssertEqual(ok.deepLink?.pairingId, pairingA)
        XCTAssertEqual(ok.deepLink?.route, try InstanceRoute(view: "chat", channel: "main", thread: "msg-01948b70"))
        XCTAssertEqual(bestAttempts.snapshot().first?.title, "lead in #main")

        // 2. Wrong sender_tag falls back generically without leaking alias or route.
        var badTagBytes = senderTag
        badTagBytes[0] ^= 0x01
        let badTag = Base64URL.encode(badTagBytes)
        let wrongTag = await processor.process(userInfo: try makeE2EEUserInfo(tag: badTag, msgId: "msg-2"), environment: env)
        XCTAssertEqual(wrongTag.outcome, .fallbackSenderTagMismatch)
        XCTAssertEqual(wrongTag.title, "Impromptu")
        XCTAssertEqual(wrongTag.subtitle, "")
        XCTAssertEqual(wrongTag.body, "New activity")
        XCTAssertNil(wrongTag.deepLink)
        XCTAssertNil(wrongTag.badge)

        // 3. Tampered ciphertext falls back generically.
        let tampered = await processor.process(userInfo: try makeE2EEUserInfo(tag: senderTagB64, msgId: "msg-3", tamper: true), environment: env)
        XCTAssertEqual(tampered.outcome, .fallbackDecryptFailed)
        XCTAssertEqual(tampered.body, "New activity")
        XCTAssertNil(tampered.deepLink)

        // 4. Before first unlock falls back generically without crashing.
        pushStore.setLockedBeforeFirstUnlock(true)
        let bfu = await processor.process(userInfo: try makeE2EEUserInfo(tag: senderTagB64, msgId: "msg-4"), environment: env)
        XCTAssertEqual(bfu.outcome, .fallbackBeforeFirstUnlock)
        XCTAssertEqual(bfu.body, "New activity")
        XCTAssertNil(bfu.deepLink)
        pushStore.setLockedBeforeFirstUnlock(false)

        // 5. Unknown route (e.g. late push after disconnect) falls back generically.
        let unknown = await processor.process(
            userInfo: ["imp": ["v": 1, "mode": "wake", "rid": "rt_gone", "mid": "msg-5"]],
            environment: env
        )
        XCTAssertEqual(unknown.outcome, .fallbackUnknownRoute)
        XCTAssertNil(unknown.deepLink)

        // 6. Wake mode offline fallback shows local alias; online wake pulls bounded <= 64 KiB delta.
        var wakeCreds = pushCreds
        wakeCreds.mode = .wake
        try pushStore.save(wakeCreds)
        clock.advance(ms: 10_000)
        let wakeOffline = await processor.process(
            userInfo: ["imp": ["v": 1, "mode": "wake", "rid": "rt_a", "mid": "msg-6"]],
            environment: env
        )
        XCTAssertEqual(wakeOffline.outcome, .wakeOfflineFallback)
        XCTAssertEqual(wakeOffline.body, "New activity on Home Lab")
        XCTAssertEqual(wakeOffline.subtitle, "Home Lab")

        let deltaBytes = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 50, unread: 4, waiting: 2, messageBody: "Deploy approved")
        transport.setHandler { req in
            XCTAssertEqual(req.maxResponseBytes, ImpromptuConstants.maxPushDeltaBytes)
            XCTAssertLessThanOrEqual(req.timeoutSeconds, 10.0)
            return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"d50\""], body: deltaBytes)
        }
        clock.advance(ms: 10_000)
        let wakeOnline = await processor.process(
            userInfo: ["imp": ["v": 1, "mode": "wake", "rid": "rt_a", "mid": "msg-7"]],
            environment: env
        )
        XCTAssertEqual(wakeOnline.outcome, .wakeFetched)
        XCTAssertEqual(wakeOnline.subtitle, "Home Lab")
        XCTAssertEqual(wakeOnline.body, "Deploy approved")
        XCTAssertEqual(wakeOnline.badge, 6)
        XCTAssertEqual(wakeOnline.deepLink?.route, try InstanceRoute(view: "chat", channel: "main", thread: "thr-50"))
        XCTAssertEqual(wakeOnline.stagedDelta?.headSeq, 50)
        #else
        throw XCTSkip("CryptoKit unavailable on this host")
        #endif
    }

    func testDeltaCacheETag304CapsTTLIdentityFenceAndConcurrency() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root, maxEntries: 3, maxTotalBytes: 256 * 1024, ttlMs: 60_000)
        let phAlice = PrincipalHash.compute("human:alice")
        let phBob = PrincipalHash.compute("human:bob")

        // Rejects oversized (> 64 KiB) and mismatched instance_id deltas.
        XCTAssertThrowsError(try StagedDeltaRecord.parseServerResponse(
            data: Data(repeating: 0x20, count: ImpromptuConstants.maxPushDeltaBytes + 1),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        ))
        XCTAssertThrowsError(try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_other", sinceSeq: 0, headSeq: 1),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        ))

        // Concurrent writes from simulated main app + NSE never corrupt JSON and respect maxEntries.
        let cache2 = AppGroupDeltaCache(rootURL: root, maxEntries: 3, maxTotalBytes: 256 * 1024, ttlMs: 60_000)
        try await withThrowingTaskGroup(of: Void.self) { group in
            for i in 1...12 {
                let target = (i % 2 == 0) ? cache : cache2
                let data = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: Int64(i - 1), headSeq: Int64(i))
                let rec = try StagedDeltaRecord.parseServerResponse(data: data, expectedInstanceId: "inst_a", principalHash: phAlice, nowMs: clock.now())
                group.addTask {
                    try target.stageDelta(rec, forPairingId: self.pairingA, etag: "W/\"\(i)\"", etagKey: "s\(i)", nowMs: clock.now())
                }
            }
            try await group.waitForAll()
        }
        let peeked = try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now())
        XCTAssertEqual(peeked.map(\.headSeq), [10, 11, 12])

        // Wrong principalHash fails closed without leaking Alice's deltas.
        let bobPeek = try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phBob, nowMs: clock.now())
        XCTAssertTrue(bobPeek.isEmpty)

        // Drain removes staged entries while preserving cursor; TTL expires old entries.
        let drained = try cache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now())
        XCTAssertEqual(drained.count, 3)
        XCTAssertTrue(try cache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).isEmpty)
        XCTAssertEqual(try cache.cursor(forPairingId: pairingA).sinceSeq, 12)

        let expiring = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 12, headSeq: 13),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try cache.stageDelta(expiring, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now())
        clock.advance(ms: 61_000)
        XCTAssertTrue(try cache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).isEmpty)

        // ETag / 304 round-trip on identical since cursor.
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let credStore = InMemoryCredentialStore()
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now()))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Home",
            principalHash: phAlice,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .e2ee,
            pushEnabled: true,
            storeId: "default",
            updatedAtMs: clock.now()
        ))
        let emptyDelta13 = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 13, headSeq: 13, messageBody: nil)
        let transport = BGTestHTTPTransport { req in
            if req.headers["If-None-Match"] == "W/\"e13\"" {
                return HTTPResponse(statusCode: 304, headers: ["ETag": "W/\"e13\""])
            }
            return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"e13\""], body: emptyDelta13)
        }
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        let fetcher = BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() })
        let first = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case .staged = first else { return XCTFail("expected staged, got \(first)") }
        clock.advance(ms: 10 * 60_000)
        let second = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case .notModified = second else { return XCTFail("expected notModified, got \(second)") }
    }

    func testBackgroundRefreshSchedulerGuardsAndBackoff() {
        var scheduler = BackgroundRefreshScheduler()
        let now: Int64 = 1_798_000_000_000
        let healthy = NetworkEnvironment(isSatisfied: true, isExpensive: false, isConstrained: false, availableStorageBytes: 1_000_000_000, isLowPowerMode: false)

        XCTAssertNil(scheduler.nextAppRefreshDelaySeconds(environment: healthy, activePairingIds: [], nowMs: now))
        XCTAssertEqual(scheduler.nextAppRefreshDelaySeconds(environment: healthy, activePairingIds: [pairingA], nowMs: now), 900)
        XCTAssertNil(scheduler.evaluate(trigger: .appRefresh, environment: healthy, pairingId: pairingA, nowMs: now))
        XCTAssertEqual(scheduler.evaluate(trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: false), pairingId: pairingA, nowMs: now), .offline)
        XCTAssertEqual(scheduler.evaluate(trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true, isLowPowerMode: true), pairingId: pairingA, nowMs: now), .lowPower)
        XCTAssertEqual(scheduler.evaluate(trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true, isConstrained: true), pairingId: pairingA, nowMs: now), .lowData)
        XCTAssertEqual(scheduler.evaluate(trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true, availableStorageBytes: 10_000), pairingId: pairingA, nowMs: now), .lowStorage)
        // Visible wake push still runs in low-power mode when online and storage is healthy.
        XCTAssertNil(scheduler.evaluate(trigger: .nseWake, environment: NetworkEnvironment(isSatisfied: true, isLowPowerMode: true), pairingId: pairingA, nowMs: now))

        scheduler.recordSuccess(pairingId: pairingA, nowMs: now)
        XCTAssertEqual(scheduler.evaluate(trigger: .appRefresh, environment: healthy, pairingId: pairingA, nowMs: now + 60_000), .rateLimited)
        XCTAssertNil(scheduler.evaluate(trigger: .appRefresh, environment: healthy, pairingId: pairingA, nowMs: now + 300_000))

        scheduler.recordFailure(pairingId: pairingA, retryAfterSeconds: nil, nowMs: now + 300_000)
        XCTAssertEqual(scheduler.nextAppRefreshDelaySeconds(environment: healthy, activePairingIds: [pairingA], nowMs: now + 300_000), 1_800)
        scheduler.recordFailure(pairingId: pairingA, retryAfterSeconds: nil, nowMs: now + 300_000)
        XCTAssertEqual(scheduler.nextAppRefreshDelaySeconds(environment: healthy, activePairingIds: [pairingA], nowMs: now + 300_000), 3_600)
        // A newly added untracked pairing is not delayed by pairingA's backoff.
        XCTAssertEqual(scheduler.nextAppRefreshDelaySeconds(environment: healthy, activePairingIds: [pairingA, pairingB], nowMs: now + 300_000), 900)
        XCTAssertEqual(scheduler.evaluate(trigger: .appRefresh, environment: healthy, pairingId: pairingA, nowMs: now + 600_000), .backoff)

        XCTAssertTrue(scheduler.evaluateBundleProcessing(environment: healthy, autoCheckEnabled: true, nowMs: now))
        XCTAssertFalse(scheduler.evaluateBundleProcessing(environment: healthy, autoCheckEnabled: false, nowMs: now))
        XCTAssertFalse(scheduler.evaluateBundleProcessing(environment: NetworkEnvironment(isSatisfied: true, isExpensive: true), autoCheckEnabled: true, nowMs: now))

        scheduler.removePairing(pairingA)
        XCTAssertEqual(scheduler.nextAppRefreshDelaySeconds(environment: healthy, activePairingIds: [pairingA], nowMs: now + 600_000), 900)
    }

    func testBackgroundOutboxDedupeProbe401RefreshOneWayAndWipe() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let serverB = try NormalizedServerURL.parse("https://b.example.com")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", accessToken: "acc_old", refreshToken: "ref_old", nowMs: clock.now()))
        try credStore.save(makeCredentials(pairingId: pairingB, instanceId: "inst_b", serverURL: serverB, deviceId: "dev_b", accessToken: "acc_b", refreshToken: "ref_b", nowMs: clock.now()))

        let sidA = try BackgroundOutboxEngine.sessionIdentifier(bundleIdentifier: "is.suo.impromptu", pairingId: pairingA)
        let sidB = try BackgroundOutboxEngine.sessionIdentifier(bundleIdentifier: "is.suo.impromptu", pairingId: pairingB)
        XCTAssertNotEqual(sidA, sidB)
        XCTAssertEqual(BackgroundOutboxEngine.pairingId(fromSessionIdentifier: sidA, bundleIdentifier: "is.suo.impromptu"), pairingA)
        XCTAssertNil(BackgroundOutboxEngine.pairingId(fromSessionIdentifier: "is.suo.impromptu.bg-outbox.not-a-uuid", bundleIdentifier: "is.suo.impromptu"))

        let transport = BGTestHTTPTransport { req in
            let path = req.url.path
            if path == "/api/auth/token" {
                let body = try JSONValue.object([
                    "device_id": .string("dev_a"),
                    "instance_id": .string("inst_a"),
                    "principal": .string("human:alice"),
                    "scopes": .array([.string("owner")]),
                    "access_token": .string("acc_new"),
                    "access_expires_in": .int(900),
                    "refresh_token": .string("ref_new"),
                    "refresh_expires_in": .int(86_400),
                ]).encodeData()
                return HTTPResponse(statusCode: 200, body: body)
            }
            if path == "/api/ops/op-interrupted" {
                return HTTPResponse(statusCode: 200, body: Data("{\"ok\":true,\"status\":\"committed\",\"seq\":77}".utf8))
            }
            if path == "/api/ops/op-401" {
                return HTTPResponse(statusCode: 404, body: Data("{\"ok\":false}".utf8))
            }
            if path == "/api/ops/op-oneway" {
                return HTTPResponse(statusCode: 404, body: Data("{\"ok\":false}".utf8))
            }
            if path == "/api/ops/op-hint" {
                return HTTPResponse(statusCode: 200, body: Data("{\"ok\":true,\"status\":\"committed\",\"seq\":81}".utf8))
            }
            return HTTPResponse(statusCode: 404)
        }

        let dispatcher = BGTestUploadDispatcher { req, _ in
            if req.clientOpId == "op-interrupted" {
                return .interrupted("connection lost on lock")
            }
            if req.clientOpId == "op-401" {
                if req.headers["Authorization"] == "Bearer acc_old" {
                    return .completed(HTTPResponse(statusCode: 401))
                }
                return .completed(HTTPResponse(statusCode: 200, body: Data("{\"ok\":true,\"head_seq\":78}".utf8)))
            }
            if req.clientOpId == "op-blob" {
                return .completed(HTTPResponse(statusCode: 201, body: Data("{\"id\":\"blob_abc\"}".utf8)))
            }
            return .completed(HTTPResponse(statusCode: 500))
        }

        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        let outbox = BackgroundOutboxEngine(
            bundleIdentifier: "is.suo.impromptu",
            cache: cache,
            transport: transport,
            uploadDispatcher: dispatcher,
            tokenProvider: tokens,
            nowMs: { clock.now() }
        )

        let items = [
            try BackgroundOutboxHandoff(
                clientOpId: "op-interrupted",
                storeId: "default",
                door: .twoWay,
                kind: "commit",
                createdAtMs: clock.now(),
                payload: .commit(preconditions: [], ops: [.object(["op": .string("put_node")])])
            ),
            // Duplicate clientOpId must be deduped.
            try BackgroundOutboxHandoff(
                clientOpId: "op-interrupted",
                storeId: "default",
                door: .twoWay,
                kind: "commit",
                createdAtMs: clock.now(),
                payload: .commit(preconditions: [], ops: [.object(["op": .string("put_node")])])
            ),
            try BackgroundOutboxHandoff(
                clientOpId: "op-401",
                storeId: "default",
                door: .twoWay,
                kind: "commit",
                createdAtMs: clock.now() + 1,
                payload: .commit(preconditions: [], ops: [.object(["op": .string("put_node")])])
            ),
            try BackgroundOutboxHandoff(
                clientOpId: "op-oneway",
                storeId: "default",
                door: .oneWay,
                kind: "commit",
                createdAtMs: clock.now() + 2,
                payload: .commit(preconditions: [], ops: [.object(["op": .string("delete_node")])])
            ),
            try BackgroundOutboxHandoff(
                clientOpId: "op-hint",
                storeId: "default",
                door: .twoWay,
                kind: "commit",
                createdAtMs: clock.now() + 3,
                payload: .hint
            ),
            try BackgroundOutboxHandoff(
                clientOpId: "op-blob",
                storeId: "default",
                door: .twoWay,
                kind: "blob",
                createdAtMs: clock.now() + 4,
                payload: .blob(data: Data("png-bytes".utf8), mimeType: "image/png", filename: "shot.png", blobId: nil)
            ),
        ]
        let accepted = try await outbox.handoff(pairingId: pairingA, items: items)
        XCTAssertEqual(accepted, BackgroundOutboxHandoffResult(inserted: 5, upgraded: 0, skipped: 0))

        // First flush interrupts on op-interrupted; second flush probes /api/ops/op-interrupted
        // (0 duplicate POST!), refreshes 401 on op-401, never POSTs op-oneway, settles hint + blob.
        let r1 = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(r1.isEmpty)
        let r2 = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(r2.count, 5)

        let byId = Dictionary(uniqueKeysWithValues: r2.map { ($0.clientOpId, $0) })
        XCTAssertEqual(byId["op-interrupted"]?.status, .acked)
        XCTAssertEqual(byId["op-interrupted"]?.deduped, true)
        XCTAssertEqual(byId["op-interrupted"]?.seq, 77)
        XCTAssertEqual(byId["op-401"]?.status, .acked)
        XCTAssertEqual(byId["op-401"]?.seq, 78)
        XCTAssertEqual(byId["op-oneway"]?.status, .notFound)
        XCTAssertEqual(byId["op-hint"]?.status, .acked)
        XCTAssertEqual(byId["op-hint"]?.seq, 81)
        XCTAssertEqual(byId["op-blob"]?.status, .acked)
        XCTAssertEqual(byId["op-blob"]?.blobId, "blob_abc")

        let uploads = dispatcher.recordedUploads()
        XCTAssertEqual(uploads.filter { $0.request.clientOpId == "op-interrupted" }.count, 1)
        XCTAssertEqual(uploads.filter { $0.request.clientOpId == "op-oneway" }.count, 0)
        XCTAssertEqual(uploads.filter { $0.request.clientOpId == "op-401" }.map { $0.request.headers["Authorization"] }, ["Bearer acc_old", "Bearer acc_new"])
        XCTAssertTrue(uploads.allSatisfy { $0.request.sessionIdentifier == sidA })
        XCTAssertTrue(uploads.allSatisfy { $0.request.headers["Idempotency-Key"] == $0.request.clientOpId })

        // Re-handing off an already-settled op is ignored; wipe cancels session & clears receipts.
        let dupAfterSettle = try await outbox.handoff(pairingId: pairingA, items: [items[0]])
        XCTAssertEqual(dupAfterSettle, BackgroundOutboxHandoffResult(inserted: 0, upgraded: 0, skipped: 0))
        await outbox.wipe(pairingId: pairingA)
        XCTAssertEqual(dispatcher.cancelledSessions().map(\.sessionId), [sidA])
        XCTAssertEqual(dispatcher.cancelledSessions().map(\.reattach), [false])
        let remainingReceipts = try await outbox.drainReceipts(pairingId: pairingA)
        XCTAssertTrue(remainingReceipts.isEmpty)
    }

    func testLiveActivityPushTokenLifecycleAndRemoteUpdateEnd() async throws {
        let driver = BGTestLiveActivityDriver()
        let coord = LiveActivityCoordinator(
            driver: driver,
            nowDate: { Date(timeIntervalSince1970: 1_798_000_000) }
        )
        let events = BGEventBox<LiveActivityPushTokenEvent>()
        let startTokens = BGEventBox<String>()
        await coord.setPushTokenEventObserver { events.append($0) }
        await coord.setPushToStartTokenObserver { startTokens.append($0) }

        await coord.recordPushToStartToken(Data(repeating: 0xAA, count: 32))
        await coord.recordPushToStartToken(Data(repeating: 0xAA, count: 32))
        XCTAssertEqual(startTokens.snapshot(), [String(repeating: "aa", count: 32)])

        let snapshot = ChromeSummarySnapshot(runningAgents: 2, needsYouCount: 0, activeTasks: 1)
        _ = await coord.sync(snapshot: snapshot, instanceId: "inst_shared", workspaceLabel: "Home", pairingId: pairingA)
        let actId = try XCTUnwrap(driver.lastStartedId())

        await coord.recordPushToken(Data(repeating: 0x12, count: 32), forActivityId: actId)
        await coord.recordPushToken(Data(repeating: 0x34, count: 32), forActivityId: actId)

        // Decode an exact BG-1 LiveActivityContentState JSON payload and apply remote push-to-update.
        let remoteJSON = Data("""
        {"phase":"needs_you","runningAgents":1,"needsYouCount":3,"activeTasks":2,
         "headline":"3 items need your input","deepLink":"impromptu://open?instance=inst_shared&view=needs_you",
         "updatedAtEpochSeconds":1798000100}
        """.utf8)
        let remoteState = try JSONDecoder().decode(ImpromptuActivityAttributes.ContentState.self, from: remoteJSON)
        let updated = await coord.handleRemoteContentUpdate(activityId: actId, state: remoteState)
        XCTAssertEqual(updated?.phase, .needsYou)
        XCTAssertEqual(updated?.needsYouCount, 3)

        // Older out-of-order remote push-to-update is ignored without regressing state.
        let staleJSON = Data("""
        {"phase":"running","runningAgents":1,"needsYouCount":0,"activeTasks":1,
         "headline":"1 agent running","deepLink":"impromptu://open?instance=inst_shared&view=tasks",
         "updatedAtEpochSeconds":1798000050}
        """.utf8)
        let staleState = try JSONDecoder().decode(ImpromptuActivityAttributes.ContentState.self, from: staleJSON)
        let afterStale = await coord.handleRemoteContentUpdate(activityId: actId, state: staleState)
        XCTAssertEqual(afterStale?.phase, .needsYou)
        XCTAssertEqual(afterStale?.deduplicated, true)

        // Remote APNs push-to-end clears active session and emits .cleared; late tokens are dropped.
        let ended = await coord.handleRemoteActivityEnded(activityId: actId)
        XCTAssertEqual(ended?.active, false)
        await coord.recordPushToken(Data(repeating: 0x56, count: 32), forActivityId: actId)

        XCTAssertEqual(events.snapshot(), [
            .updated(pairingId: pairingA, instanceId: "inst_shared", tokenHex: laToken1),
            .updated(pairingId: pairingA, instanceId: "inst_shared", tokenHex: laToken2),
            .cleared(pairingId: pairingA, instanceId: "inst_shared"),
        ])
    }

    func testNotificationDeepLinkValidationAndImpHostBridgeContract() throws {
        let link = try NotificationDeepLink(
            pairingId: pairingA.uppercased(),
            route: try InstanceRoute(view: "chat", channel: "imp::flywheel", thread: "msg-123")
        )
        let parsed = try XCTUnwrap(NotificationDeepLink.parse(userInfo: [NotificationDeepLink.userInfoKey: link.toUserInfo()]))
        XCTAssertEqual(parsed.pairingId, pairingA)
        XCTAssertEqual(parsed.route.channel, "imp::flywheel")

        let registry = InstanceRegistry(instances: [
            makeInstance(pairingId: pairingA, instanceId: "inst_a", baseURL: "https://a.example.com", alias: "A"),
        ])
        XCTAssertEqual(parsed.resolve(in: registry)?.pairingId, pairingA)
        let unpaired = try NotificationDeepLink(pairingId: pairingB, route: try InstanceRoute(view: "chat"))
        XCTAssertNil(unpaired.resolve(in: registry))

        // Rejects spoofed URL keys, non-UUIDv4 pairing_id, dot segments, and invalid route tokens.
        XCTAssertNil(NotificationDeepLink.parse(userInfo: [
            NotificationDeepLink.userInfoKey: ["pairing_id": pairingA, "view": "chat", "url": "https://evil.example"],
        ]))
        XCTAssertNil(NotificationDeepLink.parse(userInfo: [
            NotificationDeepLink.userInfoKey: ["pairing_id": "not-uuid", "view": "chat"],
        ]))
        XCTAssertNil(NotificationDeepLink.parse(userInfo: [
            NotificationDeepLink.userInfoKey: ["pairing_id": pairingA, "view": "https://evil.example"],
        ]))
        XCTAssertNil(NotificationDeepLink.parse(userInfo: [
            NotificationDeepLink.userInfoKey: ["pairing_id": pairingA, "view": ".."],
        ]))

        // Capabilities: paired Zone B exposes push + background; Demo Mode omits both.
        for cap in ["push.v1", "push.relay_e2ee_v1", "push.relay_wake_v1", "background.delta_v1", "background.outbox_v1"] {
            XCTAssertTrue(ImpromptuConstants.impHostCapabilities.contains(cap), "missing \(cap)")
            XCTAssertFalse(ImpromptuConstants.impHostDemoCapabilities.contains(cap), "demo leaked \(cap)")
        }

        let drainEnv = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"1\",\"op\":\"background.drainStagedDeltas\",\"args\":{}}".utf8))
        XCTAssertEqual(try ImpHostRequest.decode(drainEnv), .backgroundDrainStagedDeltas)
        XCTAssertThrowsError(try ImpHostRequest.decode(drainEnv, capabilities: ImpromptuConstants.impHostDemoCapabilities, isDemoContext: true))

        let crossEnv = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"2\",\"op\":\"background.handoffOutbox\",\"args\":{\"items\":[{\"clientOpId\":\"op1\",\"storeId\":\"default\",\"door\":\"two-way\",\"kind\":\"commit\",\"createdAt\":1,\"pairingId\":\"\(pairingB)\"}]}}".utf8))
        XCTAssertThrowsError(try ImpHostRequest.decode(crossEnv))

        let zaEnv = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"3\",\"op\":\"instance.setPushMode\",\"args\":{\"pairingId\":\"\(pairingA)\",\"mode\":\"e2ee\"}}".utf8))
        XCTAssertEqual(try ZoneARequest.decode(zaEnv), .instanceSetPushMode(pairingId: pairingA, mode: .e2ee))

        // Bootstrap script splices background for paired Zone B, omits for Demo, and keeps /api/frame gated.
        let paired = try NormalizedServerURL.parse("https://a.example.com")
        let liveScript = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "ch",
            eventToken: "tok",
            initialInsets: .zero,
            enableOfflineBootGuard: false
        )
        XCTAssertTrue(liveScript.contains("drainStagedDeltas:"))
        XCTAssertTrue(liveScript.contains("onStagedDelta:"))
        XCTAssertTrue(liveScript.contains("handoffOutbox:"))
        XCTAssertTrue(liveScript.contains("drainOutboxReceipts:"))
        XCTAssertTrue(liveScript.contains("onOutboxReceipts:"))
        XCTAssertTrue(liveScript.contains("'/api/frame/'"))

        let demoScript = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "ch",
            eventToken: "tok",
            initialInsets: .zero,
            enableOfflineBootGuard: false,
            capabilities: ImpromptuConstants.impHostDemoCapabilities,
            isDemoContext: true
        )
        XCTAssertFalse(demoScript.contains("background: freeze({"))

        #if canImport(JavaScriptCore)
        let ctx = try XCTUnwrap(JSContext())
        _ = ctx.evaluateScript("""
        var __posted = [], __listeners = {}, __deltas = [], __receipts = [];
        function EventTarget() {}
        EventTarget.prototype.addEventListener = function(k, fn) {
          if (this === window) { (__listeners[k] = __listeners[k] || []).push(fn); }
        };
        EventTarget.prototype.removeEventListener = function() {};
        var document = { addEventListener: function() {}, readyState: 'complete' };
        var window = {
          location: { origin: 'https://a.example.com', pathname: '/', href: 'https://a.example.com/' },
          addEventListener: function(k, fn) { (__listeners[k] = __listeners[k] || []).push(fn); },
          removeEventListener: function() {},
          webkit: { messageHandlers: { impHost: { postMessage: function(msg) {
            __posted.push(msg);
            return Promise.resolve({ ok: true, accepted: true, deltas: [], receipts: [] });
          } } } }
        };
        window.top = window;
        window.self = window;
        """)
        _ = ctx.evaluateScript(liveScript)
        XCTAssertNil(ctx.exception, "Bootstrap JS threw: \(String(describing: ctx.exception))")
        XCTAssertEqual(
            ctx.evaluateScript("Object.isFrozen(window.ImpHost) && Object.isFrozen(window.ImpHost.background)")?.toBool(),
            true
        )
        _ = ctx.evaluateScript("""
        window.ImpHost.background.onStagedDelta(function(d) { __deltas.push(d.headSeq); });
        window.ImpHost.background.onOutboxReceipts(function(r) { __receipts.push(r.length); });
        (__listeners['ch'] || []).forEach(function(fn) {
          fn({ detail: { token: 'tok', kind: 'stagedDelta', payload: { v: 1, headSeq: 7 } } });
          fn({ detail: { token: 'bad', kind: 'stagedDelta', payload: { v: 1, headSeq: 99 } } });
          fn({ detail: { token: 'tok', kind: 'outboxReceipts', payload: [{ clientOpId: 'op-1', status: 'acked' }] } });
        });
        window.ImpHost.background.setBadge(4);
        window.ImpHost.background.drainStagedDeltas();
        window.ImpHost.background.handoffOutbox([{ clientOpId: 'op-1', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 1 }]);
        """)
        XCTAssertNil(ctx.exception)
        XCTAssertEqual(ctx.evaluateScript("JSON.stringify(__deltas)")?.toString(), "[7]")
        XCTAssertEqual(ctx.evaluateScript("JSON.stringify(__receipts)")?.toString(), "[1]")
        XCTAssertEqual(
            ctx.evaluateScript("JSON.stringify(__posted.map(function(m){return m.op;}))")?.toString(),
            "[\"background.setBadge\",\"background.drainStagedDeltas\",\"background.handoffOutbox\"]"
        )

        let sandboxCtx = try XCTUnwrap(JSContext())
        _ = sandboxCtx.evaluateScript("""
        var document = { addEventListener: function() {}, readyState: 'complete' };
        var window = {
          location: { origin: 'https://a.example.com', pathname: '/api/frame/cap123', href: 'https://a.example.com/api/frame/cap123' },
          addEventListener: function() {},
          removeEventListener: function() {},
          webkit: { messageHandlers: { impHost: { postMessage: function() { return Promise.resolve({}); } } } }
        };
        window.top = window;
        window.self = window;
        """)
        _ = sandboxCtx.evaluateScript(liveScript)
        XCTAssertNil(sandboxCtx.exception)
        XCTAssertEqual(sandboxCtx.evaluateScript("typeof window.ImpHost")?.toString(), "undefined")
        #endif

        var gate = ImpHostGate(pairedServer: paired)
        let frameURL = URL(string: "https://a.example.com/api/frame/cap123")
        let frameCtx = FrameContext(
            isMainFrame: true,
            securityOrigin: WebOrigin(scheme: "https", host: "a.example.com", port: 443),
            frameURL: frameURL,
            webViewURL: frameURL
        )
        XCTAssertThrowsError(try gate.authorize(
            frame: frameCtx,
            body: ["v": 1, "id": "4", "op": "background.drainStagedDeltas", "args": [:]],
            now: 10,
            isOnline: true
        ))
        let offOriginURL = URL(string: "https://evil.example.com/")
        let offOriginCtx = FrameContext(
            isMainFrame: true,
            securityOrigin: WebOrigin(scheme: "https", host: "evil.example.com", port: 443),
            frameURL: offOriginURL,
            webViewURL: offOriginURL
        )
        XCTAssertThrowsError(try gate.authorize(
            frame: offOriginCtx,
            body: ["v": 1, "id": "5", "op": "push.getStatus", "args": [:]],
            now: 10,
            isOnline: true
        ))
    }

    func testDeltaCachePreservesStagedDeltasResyncAndPaginationOnQuietPoll() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let phAlice = PrincipalHash.compute("human:alice")

        // 1. Stage 10 -> 15 with a message, then a quiet 15 -> 15 empty poll with refreshed badges.
        let d10to15 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 10, headSeq: 15, unread: 2, waiting: 1, messageBody: "m15"),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try cache.stageDelta(d10to15, forPairingId: pairingA, etag: "W/\"e10_15\"", etagKey: "default|10|50", nowMs: clock.now())
        clock.advance(ms: 60_000)
        let quiet15 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 15, headSeq: 15, unread: 5, waiting: 2, messageBody: nil),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try cache.stageDelta(quiet15, forPairingId: pairingA, etag: "W/\"e15_15\"", etagKey: "default|15|50", nowMs: clock.now())

        let afterQuiet = try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now())
        XCTAssertEqual(afterQuiet.count, 1)
        XCTAssertEqual(afterQuiet.first?.sinceSeq, 10)
        XCTAssertEqual(afterQuiet.first?.headSeq, 15)
        XCTAssertEqual(afterQuiet.first?.messages.count, 1)
        XCTAssertEqual(afterQuiet.first?.badges.unread, 5)
        XCTAssertEqual(afterQuiet.first?.badges.waiting, 2)
        let cur15 = try cache.cursor(forPairingId: pairingA)
        XCTAssertEqual(cur15.sinceSeq, 15)
        XCTAssertEqual(cur15.etag, "W/\"e15_15\"")
        XCTAssertEqual(cur15.etagKey, "default|15|50")

        // 2. A resyncRequired entry at headSeq=20 survives both a quiet 20 -> 20 poll and a non-resync 15 -> 20.
        let resync20 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 15, headSeq: 20, unread: 3, waiting: 0, resyncRequired: true, messageBody: nil),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try cache.stageDelta(resync20, forPairingId: pairingA, etag: "W/\"r20\"", etagKey: "default|15|50", nowMs: clock.now())
        let quiet20 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 20, headSeq: 20, unread: 4, waiting: 1, messageBody: nil),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try cache.stageDelta(quiet20, forPairingId: pairingA, etag: "W/\"q20\"", etagKey: "default|20|50", nowMs: clock.now())
        let staleNonResync20 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 15, headSeq: 20, unread: 4, waiting: 1, messageBody: "stale"),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try cache.stageDelta(staleNonResync20, forPairingId: pairingA, etag: "W/\"s20\"", etagKey: "default|15|50", nowMs: clock.now())
        let afterResync = try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now())
        XCTAssertEqual(afterResync.count, 1)
        XCTAssertEqual(afterResync.first?.resyncRequired, true)
        XCTAssertEqual(afterResync.first?.sinceSeq, 15)
        XCTAssertEqual(afterResync.first?.badges.unread, 4)

        // 3. Paginated hasMore deltas sharing headSeq=30 keep both pages and survive a quiet 30 -> 30 poll.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        let page1 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 20, headSeq: 30, unread: 2, waiting: 0, hasMore: true, nextSince: 25, messageBody: "p1"),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        let page2 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 25, headSeq: 30, unread: 2, waiting: 0, hasMore: false, nextSince: 30, messageBody: "p2"),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        let quiet30 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 30, headSeq: 30, unread: 7, waiting: 0, messageBody: nil),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try cache.stageDelta(page1, forPairingId: pairingA, etag: "W/\"p1\"", etagKey: "default|20|50", nowMs: clock.now())
        XCTAssertEqual(try cache.cursor(forPairingId: pairingA).sinceSeq, 25)
        try cache.stageDelta(page2, forPairingId: pairingA, etag: "W/\"p2\"", etagKey: "default|25|50", nowMs: clock.now())
        try cache.stageDelta(quiet30, forPairingId: pairingA, etag: "W/\"q30\"", etagKey: "default|30|50", nowMs: clock.now())
        let pages = try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now())
        XCTAssertEqual(pages.map(\.sinceSeq), [20, 25])
        XCTAssertEqual(pages.map(\.headSeq), [30, 30])
        XCTAssertEqual(pages.map(\.hasMore), [true, false])
        XCTAssertEqual(pages.last?.badges.unread, 7)

        // 4. End-to-end fetcher: 0 -> 15 followed by quiet 15 -> 15 then 304 preserves (0, 15) and omits subscription_id.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let credStore = InMemoryCredentialStore()
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now()))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Home",
            principalHash: phAlice,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .e2ee,
            pushEnabled: true,
            storeId: "default",
            updatedAtMs: clock.now()
        ))
        let body0to15 = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 15, unread: 1, waiting: 0, messageBody: "hello")
        let body15to15 = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 15, headSeq: 15, unread: 2, waiting: 0, messageBody: nil)
        let transport = BGTestHTTPTransport { req in
            let q = URLComponents(url: req.url, resolvingAgainstBaseURL: false)?.queryItems ?? []
            let since = q.first(where: { $0.name == "since" })?.value
            if since == "0" {
                return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"0-15\""], body: body0to15)
            }
            if req.headers["If-None-Match"] == "W/\"15-15\"" {
                return HTTPResponse(statusCode: 304, headers: ["ETag": "W/\"15-15\""])
            }
            return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"15-15\""], body: body15to15)
        }
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        let fetcher = BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() })
        let o1 = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case .staged = o1 else { return XCTFail("expected staged, got \(o1)") }
        clock.advance(ms: 6 * 60_000)
        let o2 = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case .staged = o2 else { return XCTFail("expected staged, got \(o2)") }
        clock.advance(ms: 6 * 60_000)
        let o3 = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case .notModified = o3 else { return XCTFail("expected notModified, got \(o3)") }
        let fetched = try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now())
        XCTAssertEqual(fetched.map(\.sinceSeq), [0])
        XCTAssertEqual(fetched.first?.messages.count, 1)
        XCTAssertEqual(fetched.first?.badges.unread, 2)
        XCTAssertTrue(transport.requests().allSatisfy { !($0.url.query ?? "").contains("subscription_id=") })
    }

    func testBackgroundOutboxRejectsUnvalidated200UploadAndProbeResponses() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now()))

        let transport = BGTestHTTPTransport { _ in
            HTTPResponse(statusCode: 200, body: Data("<html>SSO login</html>".utf8))
        }
        let dispatcher = BGTestUploadDispatcher { _, _ in
            .completed(HTTPResponse(statusCode: 200, body: Data("<html>SSO login</html>".utf8)))
        }
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        let outbox = BackgroundOutboxEngine(cache: cache, transport: transport, uploadDispatcher: dispatcher, tokenProvider: tokens, nowMs: { clock.now() })

        let commitItem = try BackgroundOutboxHandoff(
            clientOpId: "op-html-commit",
            storeId: "default",
            door: .twoWay,
            kind: "commit",
            createdAtMs: clock.now(),
            payload: .commit(preconditions: [], ops: [.object(["op": .string("put_node")])])
        )
        let blobItem = try BackgroundOutboxHandoff(
            clientOpId: "op-html-blob",
            storeId: "default",
            door: .twoWay,
            kind: "blob",
            createdAtMs: clock.now() + 1,
            payload: .blob(data: Data("abc".utf8), mimeType: "image/png", filename: "a.png", blobId: "local_hint")
        )
        _ = try await outbox.handoff(pairingId: pairingA, items: [commitItem, blobItem])
        let payloadsDir = try cache.outboxDirectory(for: pairingA).appendingPathComponent("payloads", isDirectory: true)

        // HTML 200 on commit upload must NOT ack or delete payload.
        let rHtml = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(rHtml.isEmpty)
        let pendingAfterHtml = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingAfterHtml, 2)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: payloadsDir.path).count, 2)

        // HTML 200 and bogus status on /api/ops probe must abort without settling or deleting payload.
        let rProbeHtml = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(rProbeHtml.isEmpty)
        transport.setHandler { _ in HTTPResponse(statusCode: 200, body: Data("{\"status\":\"bogus\"}".utf8)) }
        let rProbeBogus = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(rProbeBogus.isEmpty)
        let pendingAfterProbe = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingAfterProbe, 2)

        // JSON 200 missing head_seq or negative head_seq must NOT ack commit.
        transport.setHandler { _ in HTTPResponse(statusCode: 404) }
        dispatcher.setHandler { _, _ in .completed(HTTPResponse(statusCode: 200, body: Data("{\"ok\":true}".utf8))) }
        let rNoSeq = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(rNoSeq.isEmpty)
        dispatcher.setHandler { _, _ in .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":-1}".utf8))) }
        let rNegSeq = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(rNegSeq.isEmpty)

        // Valid commit settles, while blob 201 missing id / empty id / oversized id stays pending.
        let hugeId = String(repeating: "x", count: 129)
        dispatcher.setHandler { req, _ in
            if req.clientOpId == "op-html-commit" {
                return .completed(HTTPResponse(statusCode: 200, body: Data("{\"ok\":true,\"head_seq\":12}".utf8)))
            }
            return .completed(HTTPResponse(statusCode: 201, body: Data("{\"ok\":true}".utf8)))
        }
        let rCommitOnly = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(rCommitOnly.map(\.clientOpId), ["op-html-commit"])
        dispatcher.setHandler { _, _ in .completed(HTTPResponse(statusCode: 201, body: Data("{\"id\":\"\"}".utf8))) }
        let rEmptyId = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(rEmptyId.isEmpty)
        dispatcher.setHandler { _, _ in .completed(HTTPResponse(statusCode: 201, body: Data("{\"id\":\"\(hugeId)\"}".utf8))) }
        let rHugeId = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(rHugeId.isEmpty)
        let pendingBlob = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingBlob, 1)

        // Deferred background completion with HTML 200 also stays pending; valid id settles.
        let deferredHtml = await outbox.recordBackgroundUploadCompletion(
            pairingId: pairingA,
            clientOpId: "op-html-blob",
            response: HTTPResponse(statusCode: 200, body: Data("<html>login</html>".utf8)),
            errorDescription: nil
        )
        XCTAssertNil(deferredHtml)
        let deferredOk = await outbox.recordBackgroundUploadCompletion(
            pairingId: pairingA,
            clientOpId: "op-html-blob",
            response: HTTPResponse(statusCode: 201, body: Data("{\"id\":\"blob_ok\"}".utf8)),
            errorDescription: nil
        )
        XCTAssertEqual(deferredOk?.blobId, "blob_ok")
        let pendingFinal = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingFinal, 0)
    }

    func testRepairAndForegroundRevokeWipeBackgroundStateAndRevokeRelay() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let pushStore = InMemoryPushCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let instA = makeInstance(pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, alias: "Home")
        let regStore = try InMemoryRegistryStore(initial: InstanceRegistry(instances: [instA]))
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_1", principal: "human:alice", nowMs: clock.now()))

        let counter = BGEventBox<Int>()
        let transport = BGTestHTTPTransport { req in
            let path = req.url.path
            if path == "/v1/register" {
                counter.append(1)
                let n = counter.snapshot().count
                return HTTPResponse(statusCode: 200, body: try JSONValue.object([
                    "relay_token": .string("k1.rtok_\(n)"),
                    "route_id": .string("rt_r\(n)"),
                    "revoke_secret": .string("rev_r\(n)"),
                    "expires_at": .int(clock.now() + 30 * 86_400_000),
                ]).encodeData())
            }
            if path == "/v1/revoke" {
                return HTTPResponse(statusCode: 200, body: Data("{\"ok\":true}".utf8))
            }
            if path.contains("/api/push/subscriptions/") {
                return HTTPResponse(statusCode: 200, body: Data("{\"id\":\"ok\",\"muted_channels\":[]}".utf8))
            }
            if path == "/api/auth/pair/exchange" {
                return HTTPResponse(statusCode: 200, body: try JSONValue.object([
                    "device_id": .string("dev_2"),
                    "instance_id": .string("inst_a"),
                    "principal": .string("human:bob"),
                    "scopes": .array([.string("owner")]),
                    "access_token": .string("acc_bob"),
                    "access_expires_in": .int(900),
                    "refresh_token": .string("ref_bob"),
                    "refresh_expires_in": .int(86_400),
                ]).encodeData())
            }
            return HTTPResponse(statusCode: 404)
        }
        let api = ImpromptuAPIClient(transport: transport)
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: api, nowMs: { clock.now() })
        let reg = PushRegistrationCoordinator(defaultRelayURL: relayURL, transport: transport, tokenProvider: tokens, pushStore: pushStore, cache: cache, nowMs: { clock.now() })
        let dispatcher = BGTestUploadDispatcher { _, _ in .deferredToSystem }
        let outbox = BackgroundOutboxEngine(cache: cache, transport: transport, uploadDispatcher: dispatcher, tokenProvider: tokens, nowMs: { clock.now() })
        let coord = PairingCoordinator(apiClient: api, credentialStore: credStore, registryStore: regStore, partitionManager: BGTestPartitionManager(), nowMs: { clock.now() })
        await coord.setBackgroundLifecycleHooks(onDisconnect: { pid, url, creds, attemptRemote in
            await outbox.wipe(pairingId: pid)
            _ = await reg.disconnectAndWipe(pairingId: pid, serverURL: url, credentials: creds, attemptRemote: attemptRemote)
        })

        // 1. Re-pair via exchangePairing as a different principal wipes Alice's outbox/push keys and revokes relay (no server DELETE).
        let meta1 = try await reg.enable(pairingId: pairingA, instance: instA, serverURL: serverA, mode: .e2ee, apnsTokenHex: apnsTokenA, env: .prod)
        _ = try await coord.recordPushRegistration(pairingId: pairingA, meta: meta1)
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(
                clientOpId: "alice-op",
                storeId: "default",
                door: .twoWay,
                kind: "commit",
                createdAtMs: clock.now(),
                payload: .commit(preconditions: [], ops: [.object(["op": .string("put_node")])])
            ),
        ])
        _ = try await coord.exchangePairing(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a", code: "K7M4-P9Q2", deviceLabel: "iPhone")
        let pendingAfterRepair = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingAfterRepair, 0)
        XCTAssertNil(try pushStore.load(pairingId: pairingA))
        XCTAssertEqual(try regStore.load().instance(forPairingId: pairingA)?.push.enabled, false)

        // 2. Re-pair via storeOIDCTokens as a different instanceId also wipes & revokes relay without server DELETE.
        _ = try await reg.enable(pairingId: pairingA, instance: instA, serverURL: serverA, mode: .e2ee, apnsTokenHex: apnsTokenA, env: .prod)
        try await coord.storeOIDCTokens(
            pairingId: pairingA,
            serverURL: serverA,
            pair: TokenPairResponse(
                deviceId: "dev_3",
                instanceId: "inst_new",
                principal: "human:bob",
                scopes: ["owner"],
                accessToken: "acc_3",
                accessExpiresIn: 900,
                refreshToken: "ref_3",
                refreshExpiresIn: 86_400
            )
        )
        XCTAssertNil(try pushStore.load(pairingId: pairingA))

        // 3. Same-instance/same-principal deviceId change fences syncProfiles, rotateIfNeeded, and enable.
        let instNew = makeInstance(pairingId: pairingA, instanceId: "inst_new", baseURL: serverA.baseURLString, alias: "Home")
        try regStore.save(InstanceRegistry(instances: [instNew]))
        _ = try await reg.enable(pairingId: pairingA, instance: instNew, serverURL: serverA, mode: .e2ee, apnsTokenHex: apnsTokenA, env: .prod)
        let dev3Key = try XCTUnwrap(try pushStore.load(pairingId: pairingA)).privateKeyB64URL
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_new", serverURL: serverA, deviceId: "dev_4", principal: "human:bob", nowMs: clock.now()))
        clock.advance(ms: 25 * 86_400_000)
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_new", serverURL: serverA, deviceId: "dev_4", principal: "human:bob", nowMs: clock.now()))
        let rotStale = try await reg.rotateIfNeeded(pairingId: pairingA, instance: instNew, serverURL: serverA, apnsTokenHex: apnsTokenA, env: .prod)
        XCTAssertNil(rotStale)
        await reg.syncProfiles(from: try regStore.load(), credentialStore: credStore)
        XCTAssertEqual(try cache.profile(forPairingId: pairingA)?.pushEnabled, false)
        XCTAssertNil(try cache.profile(forPairingId: pairingA)?.routeId)

        // 4. Foreground handleIdentityMismatch and disconnect(attemptServerRevoke: false) revoke relay (incl. LA) without server DELETE.
        _ = try await reg.enable(pairingId: pairingA, instance: instNew, serverURL: serverA, mode: .e2ee, apnsTokenHex: apnsTokenA, env: .prod)
        let dev4Key = try XCTUnwrap(try pushStore.load(pairingId: pairingA)).privateKeyB64URL
        XCTAssertNotEqual(dev3Key, dev4Key)
        try await reg.updateLiveActivityToken(pairingId: pairingA, serverURL: serverA, rawTokenHex: laToken1, env: .prod)
        _ = try await coord.handleIdentityMismatch(pairingId: pairingA, uuid: try XCTUnwrap(UUID(uuidString: pairingA)))

        _ = try await reg.enable(pairingId: pairingA, instance: instNew, serverURL: serverA, mode: .e2ee, apnsTokenHex: apnsTokenA, env: .prod)
        _ = try await coord.disconnect(pairingId: pairingA, attemptServerRevoke: false)

        let serverDeletes = transport.requests().filter { $0.method == .delete }
        XCTAssertTrue(serverDeletes.isEmpty, "expected zero server DELETEs, got \(serverDeletes.map(\.url.path))")
        let revoked = Set(transport.requests()
            .filter { $0.url.path == "/v1/revoke" }
            .compactMap(\.body)
            .compactMap { try? JSONValue.parse(data: $0).objectValue?["relay_token"]?.stringValue })
        XCTAssertEqual(revoked, Set(["k1.rtok_1", "k1.rtok_2", "k1.rtok_3", "k1.rtok_4", "k1.rtok_5", "k1.rtok_6"]))
    }

    func testBackgroundOutboxBoundsCommitPayloadAndPaginatesReceipts() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now()))

        let transport = BGTestHTTPTransport { _ in HTTPResponse(statusCode: 404) }
        let longBlobId = String(repeating: "b", count: 128)
        let dispatcher = BGTestUploadDispatcher { _, _ in
            .completed(HTTPResponse(statusCode: 201, body: Data("{\"id\":\"\(longBlobId)\"}".utf8)))
        }
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        let outbox = BackgroundOutboxEngine(cache: cache, transport: transport, uploadDispatcher: dispatcher, tokenProvider: tokens, nowMs: { clock.now() })

        // Commit exceeding maxOutboxPayloadBytes (8 MiB) must not be persisted even though < 16 MiB total.
        let oversizedCommit = try BackgroundOutboxHandoff(
            clientOpId: "op-oversized",
            storeId: "default",
            door: .twoWay,
            kind: "commit",
            createdAtMs: clock.now(),
            payload: .commit(preconditions: [], ops: [.string(String(repeating: "a", count: ImpromptuConstants.maxOutboxPayloadBytes + 1))])
        )
        let oversizedRes = try await outbox.handoff(pairingId: pairingA, items: [oversizedCommit])
        XCTAssertEqual(oversizedRes, BackgroundOutboxHandoffResult(inserted: 0, upgraded: 0, skipped: 1))
        XCTAssertFalse(oversizedRes.acceptedAll)
        let pendingOversized = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingOversized, 0)

        // Settle 200 receipts with 128-byte IDs (> 64 KiB total) in two 100-item batches.
        let longStore = String(repeating: "s", count: 120)
        var expectedIds: [String] = []
        for batch in 0..<2 {
            var items: [BackgroundOutboxHandoff] = []
            for i in 0..<100 {
                let idx = batch * 100 + i
                let prefix = String(format: "op-%03d-", idx)
                let opId = prefix + String(repeating: "z", count: 128 - prefix.count)
                expectedIds.append(opId)
                items.append(try BackgroundOutboxHandoff(
                    clientOpId: opId,
                    storeId: longStore,
                    door: .twoWay,
                    kind: "blob",
                    createdAtMs: clock.now() + Int64(idx),
                    payload: .blob(data: Data([0x01]), mimeType: "application/octet-stream", filename: nil, blobId: nil)
                ))
            }
            _ = try await outbox.handoff(pairingId: pairingA, items: items)
            let settled = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
            XCTAssertEqual(settled.count, 100)
        }

        let maxReply = ImpHostRequest.backgroundDrainOutboxReceipts.maxReplyBytes
        var drainedIds: [String] = []
        var pages = 0
        while pages < 10 {
            let page = try await outbox.drainReceipts(pairingId: pairingA)
            if page.isEmpty { break }
            pages += 1
            let reply = JSONValue.object(["receipts": .array(page.map { $0.toJSONValue() })])
            XCTAssertNoThrow(try reply.validate(maxBytes: maxReply, rejectTier1Keys: true))
            drainedIds.append(contentsOf: page.map(\.clientOpId))
        }
        XCTAssertGreaterThan(pages, 1)
        XCTAssertEqual(drainedIds, expectedIds)
    }

    func testColdRelaunchReattachBFUAbsenceOriginGuardsAndRelayFailClosed() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let pushStore = InMemoryPushCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let instA = makeInstance(pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, alias: "Home")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now()))

        // 1. Upload target origin/path & TLS server-trust origin guards + reserved Idempotency-Key.
        let orig = URL(string: "https://a.example.com/api/commit?store_id=default")
        XCTAssertTrue(BackgroundOutboxEngine.isSameUploadTarget(responseURL: URL(string: "https://a.example.com:443/api/commit"), originalRequestURL: orig))
        XCTAssertFalse(BackgroundOutboxEngine.isSameUploadTarget(responseURL: URL(string: "https://sso.example.com/login"), originalRequestURL: orig))
        XCTAssertFalse(BackgroundOutboxEngine.isSameUploadTarget(responseURL: URL(string: "https://a.example.com/login"), originalRequestURL: orig))
        XCTAssertFalse(BackgroundOutboxEngine.isSameUploadTarget(responseURL: URL(string: "http://a.example.com/api/commit"), originalRequestURL: orig))
        XCTAssertFalse(BackgroundOutboxEngine.isSameUploadTarget(responseURL: nil, originalRequestURL: orig))
        XCTAssertTrue(BackgroundOutboxEngine.matchesServerTrustOrigin(host: "A.EXAMPLE.COM", port: 443, expectedOrigin: serverA.origin))
        XCTAssertFalse(BackgroundOutboxEngine.matchesServerTrustOrigin(host: "sso.example.com", port: 443, expectedOrigin: serverA.origin))
        XCTAssertFalse(BackgroundOutboxEngine.matchesServerTrustOrigin(host: "a.example.com", port: 8443, expectedOrigin: serverA.origin))
        XCTAssertFalse(BackgroundOutboxEngine.matchesServerTrustOrigin(host: "a.example.com", port: 443, expectedOrigin: nil))
        XCTAssertTrue(ImpromptuConstants.reservedProxyHeaderNames.contains("idempotency-key"))
        XCTAssertTrue(PairingCredentials.sanitizeProxyHeaders(["Idempotency-Key": "spoof", "X-Proxy": "ok"])["Idempotency-Key"] == nil)

        // 2. Configured IMPPushRelayURL defaults only when absent/empty/unexpanded; invalid overrides fail closed.
        XCTAssertEqual(PushRelayURL.resolveConfigured(nil), ImpromptuConstants.defaultPushRelayURL)
        XCTAssertEqual(PushRelayURL.resolveConfigured("   "), ImpromptuConstants.defaultPushRelayURL)
        XCTAssertEqual(PushRelayURL.resolveConfigured("$(IMP_PUSH_RELAY_URL)"), ImpromptuConstants.defaultPushRelayURL)
        XCTAssertEqual(PushRelayURL.resolveConfigured("https://relay.example.internal"), "https://relay.example.internal")
        XCTAssertEqual(PushRelayURL.resolveConfigured("https://10.0.0.5"), "https://10.0.0.5")

        let transport = BGTestHTTPTransport { _ in HTTPResponse(statusCode: 404) }
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        for bad in ["https://relay.example.internal", "https://10.0.0.5", "not-a-url"] {
            let badReg = PushRegistrationCoordinator(
                defaultRelayURL: PushRelayURL.resolveConfigured(bad),
                transport: transport,
                tokenProvider: tokens,
                pushStore: pushStore,
                cache: cache,
                nowMs: { clock.now() }
            )
            do {
                _ = try await badReg.enable(pairingId: pairingA, instance: instA, serverURL: serverA, mode: .e2ee, apnsTokenHex: apnsTokenA, env: .prod)
                XCTFail("expected invalidRelayURL for \(bad)")
            } catch let err as PushCryptoError {
                guard case .invalidRelayURL = err else { return XCTFail("unexpected error \(err)") }
                XCTAssertEqual(err.localizedDescription, err.description)
            }
        }
        XCTAssertTrue(transport.requests().isEmpty, "invalid relay URL must never contact default relay")

        // 3. Cold-relaunch re-attach: deferred upload sets persisted marker that survives wipePairing until outbox.wipe.
        let dispatcher1 = BGTestUploadDispatcher { _, _ in .deferredToSystem }
        let outbox1 = BackgroundOutboxEngine(cache: cache, transport: transport, uploadDispatcher: dispatcher1, tokenProvider: tokens, nowMs: { clock.now() })
        let deferredItem = try BackgroundOutboxHandoff(
            clientOpId: "op-deferred",
            storeId: "default",
            door: .twoWay,
            kind: "commit",
            createdAtMs: clock.now(),
            payload: .commit(preconditions: [], ops: [.object(["op": .string("put_node")])])
        )
        _ = try await outbox1.handoff(pairingId: pairingA, items: [deferredItem], instanceId: "inst_a", principalHash: PrincipalHash.compute("human:alice"))
        _ = await outbox1.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(cache.hasActiveBackgroundSession(forPairingId: pairingA))
        // Simulate an earlier cache.wipePairing (e.g. background revocation) + cold relaunch.
        _ = try cache.wipePairing(pairingA)
        let dispatcher2 = BGTestUploadDispatcher { _, _ in .deferredToSystem }
        let outbox2 = BackgroundOutboxEngine(cache: AppGroupDeltaCache(rootURL: root), transport: transport, uploadDispatcher: dispatcher2, tokenProvider: tokens, nowMs: { clock.now() })
        await outbox2.wipe(pairingId: pairingA)
        XCTAssertEqual(dispatcher2.cancelledSessions().map(\.reattach), [true])
        XCTAssertFalse(cache.hasActiveBackgroundSession(forPairingId: pairingA))
        // Subsequent wipe without an active marker does not re-attach.
        await outbox2.wipe(pairingId: pairingA)
        XCTAssertEqual(dispatcher2.cancelledSessions().map(\.reattach), [true, false])

        // 4. Outbox identity fence drops prior principal's entry; hint upgrade & mid-flush handoff reflush cleanly.
        let phAlice = PrincipalHash.compute("human:alice")
        let phBob = PrincipalHash.compute("human:bob")
        _ = try await outbox2.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-bob", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now(), payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phBob)
        let hintRes = try await outbox2.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-up", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now(), payload: .hint),
        ], instanceId: "inst_a", principalHash: phAlice)
        XCTAssertEqual(hintRes, BackgroundOutboxHandoffResult(inserted: 1, upgraded: 0, skipped: 0))
        let upRes = try await outbox2.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-up", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now(), payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        XCTAssertEqual(upRes, BackgroundOutboxHandoffResult(inserted: 0, upgraded: 1, skipped: 0))
        XCTAssertTrue(upRes.shouldFlush)
        let lateItem = try BackgroundOutboxHandoff(clientOpId: "op-late", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 1, payload: .commit(preconditions: [], ops: []))
        dispatcher2.setHandler { req, _ in
            if req.clientOpId == "op-up" {
                _ = try await outbox2.handoff(pairingId: self.pairingA, items: [lateItem], instanceId: "inst_a", principalHash: phAlice)
                return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":1}".utf8)))
            }
            return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":2}".utf8)))
        }
        let flushed = await outbox2.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(flushed.map(\.clientOpId), ["op-up", "op-late"])
        XCTAssertEqual(dispatcher2.recordedUploads().map(\.request.clientOpId), ["op-up", "op-late"])

        // 5. Profile-guarded writes never recreate a wiped pairing; isPairingConfirmedAbsent ignores I/O/BFU errors.
        XCTAssertTrue(cache.isPairingConfirmedAbsent(pairingA))
        let delta = try StagedDeltaRecord.parseServerResponse(data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 1), expectedInstanceId: "inst_a", principalHash: phAlice, nowMs: clock.now())
        XCTAssertFalse(try cache.stageDelta(delta, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), requireProfileInstanceId: "inst_a"))
        XCTAssertEqual(try cache.setBadge(forPairingId: pairingA, badgeCount: 9, unreadCount: 9, nowMs: clock.now(), requireProfileInstanceId: "inst_a"), 0)
        try cache.mutateSchedulerIfProfileExists(forPairingId: pairingA) { $0.recordFailure(pairingId: self.pairingA, retryAfterSeconds: nil, nowMs: clock.now()) }
        XCTAssertNil(cache.loadScheduler().pairings[pairingA])

        try cache.upsertProfile(PairingBackgroundProfile(pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, localLabel: "Home", principalHash: phAlice, deviceId: "dev_a", updatedAtMs: clock.now()))
        XCTAssertFalse(cache.isPairingConfirmedAbsent(pairingA))
        let profilesFile = root.appendingPathComponent("profiles.json")
        try Data("{corrupt".utf8).write(to: profilesFile)
        XCTAssertFalse(cache.isPairingConfirmedAbsent(pairingA))
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: profilesFile.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: profilesFile.path) }
        XCTAssertFalse(cache.isPairingConfirmedAbsent(pairingA))
    }

    func testWakeModeRejectsE2EEAndLiveActivityEchoAndAuthDisable() async throws {
        // 1. LiveActivityCoordinator deduplicates local contentUpdates echo and clears push token on auth disable.
        let driver = BGTestLiveActivityDriver()
        let coord = LiveActivityCoordinator(driver: driver, nowDate: { Date(timeIntervalSince1970: 1_798_000_000) })
        let events = BGEventBox<LiveActivityPushTokenEvent>()
        await coord.setPushTokenEventObserver { events.append($0) }
        _ = await coord.sync(snapshot: ChromeSummarySnapshot(runningAgents: 1, needsYouCount: 0, activeTasks: 1), instanceId: "inst_a", workspaceLabel: "Home", pairingId: pairingA)
        let actId = try XCTUnwrap(driver.lastStartedId())
        await coord.recordPushToken(Data(repeating: 0x12, count: 32), forActivityId: actId)
        let stateJSON = Data("""
        {"phase":"running","runningAgents":1,"needsYouCount":0,"activeTasks":1,
         "headline":"1 agent running","deepLink":"impromptu://open?instance=inst_a&view=tasks",
         "updatedAtEpochSeconds":1798000000}
        """.utf8)
        let state = try JSONDecoder().decode(ImpromptuActivityAttributes.ContentState.self, from: stateJSON)
        _ = await coord.handleRemoteContentUpdate(activityId: actId, state: state)
        let echo = await coord.handleRemoteContentUpdate(activityId: actId, state: state)
        XCTAssertEqual(echo?.deduplicated, true)
        _ = await coord.handleAuthorizationChanged(enabled: false)
        XCTAssertEqual(events.snapshot(), [
            .updated(pairingId: pairingA, instanceId: "inst_a", tokenHex: laToken1),
            .cleared(pairingId: pairingA, instanceId: "inst_a"),
        ])

        // 2. Switching e2ee -> wake rotates keypair and NSE rejects e2ee envelopes in wake mode.
        #if canImport(CryptoKit)
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let pushStore = InMemoryPushCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let instA = makeInstance(pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, alias: "Home")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now()))
        let transport = BGTestHTTPTransport { req in
            if req.url.path == "/v1/register" {
                return HTTPResponse(statusCode: 200, body: try JSONValue.object([
                    "relay_token": .string("k1.tok_w"),
                    "route_id": .string("rt_w"),
                    "revoke_secret": .string("rev_w"),
                    "expires_at": .int(clock.now() + 30 * 86_400_000),
                ]).encodeData())
            }
            return HTTPResponse(statusCode: 200, body: Data("{\"ok\":true,\"muted_channels\":[]}".utf8))
        }
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        let reg = PushRegistrationCoordinator(defaultRelayURL: relayURL, transport: transport, tokenProvider: tokens, pushStore: pushStore, cache: cache, nowMs: { clock.now() })
        _ = try await reg.enable(pairingId: pairingA, instance: instA, serverURL: serverA, mode: .e2ee, apnsTokenHex: apnsTokenA, env: .prod)
        let e2eeCreds = try XCTUnwrap(try pushStore.load(pairingId: pairingA))
        _ = try await reg.enable(pairingId: pairingA, instance: instA, serverURL: serverA, mode: .wake, apnsTokenHex: apnsTokenA, env: .prod)
        let wakeCreds = try XCTUnwrap(try pushStore.load(pairingId: pairingA))
        XCTAssertNotEqual(e2eeCreds.privateKeyB64URL, wakeCreds.privateKeyB64URL)
        XCTAssertNotEqual(e2eeCreds.senderTagB64URL, wakeCreds.senderTagB64URL)

        let processor = NotificationServiceProcessor(
            pushStore: pushStore,
            cache: cache,
            deltaFetcher: BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() }),
            nowMs: { clock.now() }
        )
        let rejected = await processor.process(
            userInfo: ["imp": ["v": 1, "mode": "e2ee", "rid": "rt_w", "mid": "m1", "enc": "AA", "ct": "BB"]],
            environment: NetworkEnvironment(isSatisfied: true)
        )
        XCTAssertEqual(rejected.outcome, .fallbackInvalidEnvelope)
        #endif
    }

    func testBackgroundOutboxDirectStoreRoutesAndRecordSchemas() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://store.example.ts.net")
        try credStore.save(makeCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            serverURL: serverA,
            deviceId: "dev_a",
            principal: "human:alice",
            nowMs: clock.now()
        ))

        let phAlice = PrincipalHash.compute("human:alice")
        let profile = PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Store",
            principalHash: phAlice,
            deviceId: "dev_a",
            storeApiPrefix: "/api/v1",
            updatedAtMs: clock.now()
        )
        try cache.upsertProfile(profile)
        XCTAssertEqual(try cache.profile(forPairingId: pairingA)?.storeApiPrefix, "/api/v1")

        let sampleSha = String(repeating: "cd34ef56", count: 8)
        let probeAttempt = BGEventBox<Int>()
        let transport = BGTestHTTPTransport { req in
            XCTAssertEqual(req.headers[StoreHttpProtocol.protocolVersionHeader], "2")
            XCTAssertEqual(req.headers[StoreHttpProtocol.principalHeader], "human:alice")
            if req.url.path == "/api/v1/ops/op-probe-v2" {
                probeAttempt.append(1)
                if probeAttempt.snapshot().count == 1 {
                    return HTTPResponse(statusCode: 202, body: Data("{\"record\":{\"status\":\"pending\"}}".utf8))
                }
                return HTTPResponse(statusCode: 200, body: Data("{\"record\":{\"status\":\"committed\",\"result_seq\":42}}".utf8))
            }
            if req.url.path == "/api/v1/ops/op-unknown-v2" {
                return HTTPResponse(statusCode: 409, body: Data("{\"ok\":false,\"code\":\"E_OP_UNKNOWN\",\"record\":{\"status\":\"unknown\"}}".utf8))
            }
            return HTTPResponse(statusCode: 404)
        }
        let dispatcher = BGTestUploadDispatcher { req, _ in
            XCTAssertEqual(req.headers[StoreHttpProtocol.protocolVersionHeader], "2")
            XCTAssertEqual(req.headers[StoreHttpProtocol.principalHeader], "human:alice")
            if req.url.path == "/api/v1/blobs" {
                let body = "{\"sha256\":\"\(sampleSha)\",\"mime_type\":\"image/png\",\"size_bytes\":3,\"created\":false}"
                return .completed(HTTPResponse(statusCode: 200, body: Data(body.utf8)))
            }
            if req.url.path == "/api/v1/commit" {
                return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":43}".utf8)))
            }
            return .completed(HTTPResponse(statusCode: 404))
        }
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: ImpromptuAPIClient(transport: transport), nowMs: { clock.now() })
        let outbox = BackgroundOutboxEngine(cache: cache, transport: transport, uploadDispatcher: dispatcher, tokenProvider: tokens, nowMs: { clock.now() })

        let probeItem = try BackgroundOutboxHandoff(
            clientOpId: "op-probe-v2",
            storeId: "default",
            door: .oneWay,
            kind: "commit",
            createdAtMs: clock.now(),
            payload: .hint
        )
        let unknownItem = try BackgroundOutboxHandoff(
            clientOpId: "op-unknown-v2",
            storeId: "default",
            door: .oneWay,
            kind: "commit",
            createdAtMs: clock.now() + 1,
            payload: .hint
        )
        let commitItem = try BackgroundOutboxHandoff(
            clientOpId: "op-commit-v2",
            storeId: "default",
            door: .twoWay,
            kind: "commit",
            createdAtMs: clock.now() + 2,
            payload: .commit(preconditions: [], ops: [.object(["PutNode": .object(["id": .string("n1")])])])
        )
        let blobItem = try BackgroundOutboxHandoff(
            clientOpId: "op-blob-v2",
            storeId: "default",
            door: .twoWay,
            kind: "blob",
            createdAtMs: clock.now() + 3,
            payload: .blob(data: Data([1, 2, 3]), mimeType: "image/png", filename: "shot.png", blobId: "hint_1")
        )
        _ = try await outbox.handoff(pairingId: pairingA, items: [probeItem, unknownItem, commitItem, blobItem])

        // First flush: op-probe-v2 returns 202 pending (remains queued), op-unknown-v2 settles 409 unknown, commit & blob upload via /api/v1/*.
        let first = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a", apiPrefix: "/api/v1")
        XCTAssertEqual(first.first(where: { $0.clientOpId == "op-unknown-v2" })?.status, .unknown)
        XCTAssertEqual(first.first(where: { $0.clientOpId == "op-commit-v2" })?.seq, 43)
        let blobReceipt = try XCTUnwrap(first.first(where: { $0.clientOpId == "op-blob-v2" }))
        XCTAssertEqual(blobReceipt.blobId, sampleSha)
        XCTAssertTrue(blobReceipt.deduped)

        // Second flush: op-probe-v2 settles committed via record.result_seq = 42.
        let second = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a", apiPrefix: "/api/v1")
        XCTAssertEqual(second.count, 1)
        XCTAssertEqual(second.first?.clientOpId, "op-probe-v2")
        XCTAssertEqual(second.first?.status, .acked)
        XCTAssertEqual(second.first?.seq, 42)
        let pendingAfterSecond = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingAfterSecond, 0)

        let probePaths = transport.requests().map(\.url.path)
        XCTAssertEqual(probePaths, [
            "/api/v1/ops/op-probe-v2",
            "/api/v1/ops/op-unknown-v2",
            "/api/v1/ops/op-probe-v2",
        ])
        let uploadPaths = dispatcher.recordedUploads().map(\.request.url.path)
        XCTAssertEqual(uploadPaths, ["/api/v1/commit", "/api/v1/blobs"])
        XCTAssertTrue(probePaths.allSatisfy { $0.hasPrefix("/api/v1/") })
        XCTAssertTrue(uploadPaths.allSatisfy { $0.hasPrefix("/api/v1/") })

        // Proxied `/stores/<id>/api/v1` outbox fails closed on sibling `storeId` without forwarding
        // the paired store's Bearer token cross-store, while allowing matching `<id>` + `"default"`.
        let crossCommit = try BackgroundOutboxHandoff(
            clientOpId: "op-cross-commit",
            storeId: "team-b",
            door: .twoWay,
            kind: "commit",
            createdAtMs: clock.now() + 10,
            payload: .commit(preconditions: [], ops: [.object(["PutNode": .object(["id": .string("n2")])])])
        )
        let crossProbe = try BackgroundOutboxHandoff(
            clientOpId: "op-cross-probe",
            storeId: "team-b",
            door: .oneWay,
            kind: "commit",
            createdAtMs: clock.now() + 11,
            payload: .hint
        )
        _ = try await outbox.handoff(pairingId: pairingA, items: [crossCommit, crossProbe])
        let crossReceipts = await outbox.flush(
            pairingId: pairingA,
            serverURL: serverA,
            expectedInstanceId: "inst_a",
            apiPrefix: "/stores/default/api/v1"
        )
        XCTAssertEqual(crossReceipts.count, 2)
        XCTAssertTrue(crossReceipts.allSatisfy { $0.status == .failed })
        // Zero new probe or upload requests sent to `/stores/team-b/*` or `/stores/default/*`.
        XCTAssertEqual(transport.requests().count, 3)
        XCTAssertEqual(dispatcher.recordedUploads().count, 2)
    }

    func testDeltaFetcherAlignsServerPrincipalHashAndFencesNativeOwner() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let phOwner = PrincipalHash.compute("human:owner")
        let phAlice = PrincipalHash.compute("alice")
        let phAliceEmail = PrincipalHash.compute("human:Alice@Example.com")
        let phBob = PrincipalHash.compute("human:bob")
        let phAnon = PrincipalHash.compute("", authRequired: false)
        XCTAssertEqual(phOwner, "3e42b57309fcaff36495f8aa68182fc5")
        XCTAssertEqual(phAlice, "eda95b9f20dd32b1a4734df3d71c5e0b")
        XCTAssertEqual(phAliceEmail, "ba8c64e9692a4b9cff66361e710f5930")
        XCTAssertEqual(phBob, "982d33977f5f6cfdccab746598853f11")
        XCTAssertEqual(phAnon, "5430eeed859cad61d925097ec4f53246")

        // 1. Default single-user pairing (human:owner) adopts server-resolved viewer hash (alice)
        //    while staying fenced natively on owner principalHash (never crossing to alice/bob).
        let credStore = InMemoryCredentialStore()
        try credStore.save(makeCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            serverURL: serverA,
            deviceId: "dev_owner_1",
            principal: "human:owner",
            nowMs: clock.now()
        ))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Home",
            principalHash: phOwner,
            deviceId: "dev_owner_1",
            storeId: "default",
            updatedAtMs: clock.now()
        ))
        let ownerBody = try makeDeltaJSON(
            instanceId: "inst_a",
            sinceSeq: 0,
            headSeq: 10,
            principalHash: .string(phAlice)
        )
        let ownerQuiet = try makeDeltaJSON(
            instanceId: "inst_a",
            sinceSeq: 10,
            headSeq: 10,
            unread: 5,
            messageBody: nil,
            principalHash: .string(phAlice)
        )
        let ownerLegacy = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 10, headSeq: 12)
        let ownerWrongStore = try makeDeltaJSON(
            instanceId: "inst_a",
            sinceSeq: 12,
            headSeq: 14,
            principalHash: .string(phAlice),
            storeId: "extra"
        )
        let ownerAnon = try makeDeltaJSON(
            instanceId: "inst_a",
            sinceSeq: 12,
            headSeq: 15,
            principalHash: .string(phAnon)
        )
        let ownerStep = BGEventBox<Int>()
        let ownerTransport = BGTestHTTPTransport { _ in
            ownerStep.append(1)
            switch ownerStep.snapshot().count {
            case 1: return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"o1\""], body: ownerBody)
            case 2: return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"o2\""], body: ownerQuiet)
            case 3: return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"o3\""], body: ownerLegacy)
            case 4: return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"o4\""], body: ownerWrongStore)
            default: return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"o5\""], body: ownerAnon)
            }
        }
        let ownerTokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: ownerTransport),
            nowMs: { clock.now() }
        )
        let ownerFetcher = BackgroundDeltaFetcher(
            transport: ownerTransport,
            tokenProvider: ownerTokens,
            cache: cache,
            nowMs: { clock.now() }
        )
        let o1 = await ownerFetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        if case let .staged(delta, _) = o1 {
            XCTAssertEqual(delta.principalHash, phAlice)
            let wire = delta.toJSONValue().objectValue
            XCTAssertEqual(wire?["principalHash"]?.stringValue, phAlice)
            XCTAssertNil(wire?["ownerPrincipalHash"])
            XCTAssertNil(wire?["ownerDeviceId"])
        } else {
            XCTFail("expected human:owner pairing to stage server-aligned alice delta, got \(o1)")
        }

        // Quiet follow-up poll preserves native owner fence and refreshes badges.
        clock.advance(ms: 3_000)
        let o2 = await ownerFetcher.fetch(pairingId: pairingA, trigger: .nseWake, environment: NetworkEnvironment(isSatisfied: true))
        if case .staged = o2 {
            let peekOwner = try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phOwner, nowMs: clock.now())
            XCTAssertEqual(peekOwner.count, 1)
            XCTAssertEqual(peekOwner.first?.principalHash, phAlice)
            XCTAssertEqual(peekOwner.first?.sinceSeq, 0)
            XCTAssertEqual(peekOwner.first?.badges.unread, 5)
            // Even though record.principalHash == phAlice, native owner fence blocks alice/bob/other instance.
            XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).isEmpty)
            XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phBob, nowMs: clock.now()).isEmpty)
            XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_other", expectedPrincipalHash: phOwner, nowMs: clock.now()).isEmpty)
            XCTAssertTrue(try cache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).isEmpty)
        } else {
            XCTFail("expected quiet poll to stage, got \(o2)")
        }

        // Legacy server omitting principal_hash falls back to PrincipalHash.compute(creds.principal).
        clock.advance(ms: 3_000)
        let o3 = await ownerFetcher.fetch(pairingId: pairingA, trigger: .nseWake, environment: NetworkEnvironment(isSatisfied: true))
        if case let .staged(legacy, _) = o3 {
            XCTAssertEqual(legacy.principalHash, phOwner)
        } else {
            XCTFail("expected legacy server fallback to stage, got \(o3)")
        }

        // Mismatched store_id and unauthenticated `anon` hash for paired human:owner fail closed.
        clock.advance(ms: 3_000)
        let o4 = await ownerFetcher.fetch(pairingId: pairingA, trigger: .nseWake, environment: NetworkEnvironment(isSatisfied: true))
        XCTAssertEqual(o4, .failed("invalid delta"))
        clock.advance(ms: 3_000)
        let o5 = await ownerFetcher.fetch(pairingId: pairingA, trigger: .nseWake, environment: NetworkEnvironment(isSatisfied: true))
        XCTAssertEqual(o5, .failed("invalid delta"))

        // 2. Mixed-case email pairing (human:Alice@Example.com) accepts sanitized alice hash,
        //    rejects distinct human:bob hash, and stays fenced on raw credential principalHash.
        try credStore.save(makeCredentials(
            pairingId: pairingB,
            instanceId: "inst_b",
            serverURL: serverA,
            deviceId: "dev_email_1",
            principal: "human:Alice@Example.com",
            nowMs: clock.now()
        ))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingB,
            instanceId: "inst_b",
            baseURL: serverA.baseURLString,
            localLabel: "Work",
            principalHash: phAliceEmail,
            deviceId: "dev_email_1",
            storeId: "default",
            updatedAtMs: clock.now()
        ))
        let emailOk = try makeDeltaJSON(instanceId: "inst_b", sinceSeq: 0, headSeq: 7, principalHash: .string(phAlice))
        let emailSpoofBob = try makeDeltaJSON(instanceId: "inst_b", sinceSeq: 7, headSeq: 8, principalHash: .string(phBob))
        let emailStep = BGEventBox<Int>()
        let emailTransport = BGTestHTTPTransport { _ in
            emailStep.append(1)
            if emailStep.snapshot().count == 1 {
                return HTTPResponse(statusCode: 200, body: emailOk)
            }
            return HTTPResponse(statusCode: 200, body: emailSpoofBob)
        }
        let emailFetcher = BackgroundDeltaFetcher(
            transport: emailTransport,
            tokenProvider: CredentialStoreBearerProvider(
                credentialStore: credStore,
                apiClient: ImpromptuAPIClient(transport: emailTransport),
                nowMs: { clock.now() }
            ),
            cache: cache,
            nowMs: { clock.now() }
        )
        let e1 = await emailFetcher.fetch(pairingId: pairingB, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        if case let .staged(delta, _) = e1 {
            XCTAssertEqual(delta.principalHash, phAlice)
            XCTAssertEqual(
                try cache.peekStagedDeltas(forPairingId: pairingB, expectedInstanceId: "inst_b", expectedPrincipalHash: phAliceEmail, nowMs: clock.now()).map(\.principalHash),
                [phAlice]
            )
            XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingB, expectedInstanceId: "inst_b", expectedPrincipalHash: phAlice, nowMs: clock.now()).isEmpty)
        } else {
            XCTFail("expected email pairing to stage sanitized alice delta, got \(e1)")
        }
        clock.advance(ms: 3_000)
        let e2 = await emailFetcher.fetch(pairingId: pairingB, trigger: .nseWake, environment: NetworkEnvironment(isSatisfied: true))
        XCTAssertEqual(e2, .failed("invalid delta"))

        // 3. Malformed, non-string, null, padded, uppercase, or conflicting principal_hash fails closed.
        let malformed: [JSONValue] = [
            .null,
            .int(42),
            .bool(true),
            .array([.string(phAlice)]),
            .string(""),
            .string(" \(phAlice) "),
            .string(phAlice.uppercased()),
            .string(String(phAlice.dropLast())),
            .string(phAlice + "0"),
            .string(String(repeating: "g", count: 32)),
        ]
        for bad in malformed {
            let data = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 1, principalHash: bad)
            XCTAssertThrowsError(
                try StagedDeltaRecord.parseServerResponse(
                    data: data,
                    expectedInstanceId: "inst_a",
                    principalHash: phAlice,
                    nowMs: clock.now()
                ),
                "expected malformed principal_hash \(bad) to be rejected"
            )
        }
        let conflicting = try makeDeltaJSON(
            instanceId: "inst_a",
            sinceSeq: 0,
            headSeq: 1,
            principalHash: .string(phBob),
            camelPrincipalHash: .string(phAlice)
        )
        XCTAssertThrowsError(try StagedDeltaRecord.parseServerResponse(
            data: conflicting,
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        ))

        // 4. storeUid rotation evicts stale entries for the same storeId while preserving sibling storeId.
        let storeCache = AppGroupDeltaCache(rootURL: try makeTempDir())
        let s1 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 10, storeId: "default", storeUid: "uid-1"),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        let sExtra = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 4, storeId: "extra", storeUid: "uid-extra"),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        let s2 = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 3, storeId: "default", storeUid: "uid-2"),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        try storeCache.stageDelta(s1, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now())
        try storeCache.stageDelta(sExtra, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now())
        try storeCache.stageDelta(s2, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now())
        let storeEntries = try storeCache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now())
        XCTAssertEqual(storeEntries.map { "\($0.storeId):\($0.storeUid ?? ""):\($0.headSeq)" }, ["default:uid-2:3", "extra:uid-extra:4"])
        XCTAssertEqual(try storeCache.cursor(forPairingId: pairingA).sinceSeq, 3)

        // 5. Same-instance re-pair (principal or deviceId change) clears prior deltas/cursor and
        //    blocks an in-flight delta fetch from staging under the new profile.
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Home",
            principalHash: phOwner,
            deviceId: "dev_owner_2",
            storeId: "default",
            updatedAtMs: clock.now()
        ))
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phOwner, nowMs: clock.now()).isEmpty)
        XCTAssertEqual(try cache.cursor(forPairingId: pairingA).sinceSeq, 0)

        try credStore.save(makeCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            serverURL: serverA,
            deviceId: "dev_owner_2",
            principal: "human:owner",
            nowMs: clock.now()
        ))
        let raceBody = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 99, principalHash: .string(phBob))
        let raceTransport = BGTestHTTPTransport { _ in
            try cache.upsertProfile(PairingBackgroundProfile(
                pairingId: self.pairingA,
                instanceId: "inst_a",
                baseURL: serverA.baseURLString,
                localLabel: "Home",
                principalHash: phBob,
                deviceId: "dev_bob_1",
                storeId: "default",
                updatedAtMs: clock.now()
            ))
            return HTTPResponse(statusCode: 200, body: raceBody)
        }
        let raceFetcher = BackgroundDeltaFetcher(
            transport: raceTransport,
            tokenProvider: CredentialStoreBearerProvider(
                credentialStore: credStore,
                apiClient: ImpromptuAPIClient(transport: raceTransport),
                nowMs: { clock.now() }
            ),
            cache: cache,
            nowMs: { clock.now() }
        )
        let raced = await raceFetcher.fetch(pairingId: pairingA, trigger: .nseWake, environment: NetworkEnvironment(isSatisfied: true))
        XCTAssertEqual(raced, .skipped(.missingProfile))
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phBob, nowMs: clock.now()).isEmpty)
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phOwner, nowMs: clock.now()).isEmpty)
    }

    func testDeltaPrincipalHashNormalizationDeviceFenceAndLegacyDiskEntries() throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let phOwner = PrincipalHash.compute("human:owner")
        let phAlice = PrincipalHash.compute("alice")
        let phBob = PrincipalHash.compute("human:bob")
        let phAlicetag = PrincipalHash.compute("alicetag")
        let phAnon = PrincipalHash.compute("", authRequired: false)

        // 1. Plus-addressed email, generic email, non-human prefix, and authRequired = false (anon).
        let plusCred = "human:Alice+Tag@Example.com"
        let plusPH = PrincipalHash.compute(plusCred)
        let plusRec = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 1, principalHash: .string(phAlicetag)),
            expectedInstanceId: "inst_a",
            principalHash: plusPH,
            credentialPrincipal: plusCred,
            expectedStoreId: "default",
            nowMs: clock.now()
        )
        XCTAssertEqual(plusRec.principalHash, phAlicetag)
        XCTAssertThrowsError(try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 1, principalHash: .string(phAlice)),
            expectedInstanceId: "inst_a",
            principalHash: plusPH,
            credentialPrincipal: plusCred,
            nowMs: clock.now()
        ))

        let genericEmail = "human:Owner@Example.com"
        let genericRec = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 2, principalHash: .string(phAlice)),
            expectedInstanceId: "inst_a",
            principalHash: PrincipalHash.compute(genericEmail),
            credentialPrincipal: genericEmail,
            nowMs: clock.now()
        )
        XCTAssertEqual(genericRec.principalHash, phAlice)

        let agentCred = "agent:worker"
        XCTAssertThrowsError(try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 2, principalHash: .string(phAlice)),
            expectedInstanceId: "inst_a",
            principalHash: PrincipalHash.compute(agentCred),
            credentialPrincipal: agentCred,
            nowMs: clock.now()
        ))

        // Mismatched credentialPrincipal vs principalHash fails closed.
        XCTAssertThrowsError(try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 2, principalHash: .string(phAlice)),
            expectedInstanceId: "inst_a",
            principalHash: phBob,
            credentialPrincipal: "human:owner",
            nowMs: clock.now()
        ))

        // authRequired = false empty principal accepts only anon and rejects alice/owner.
        let anonRec = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 3, principalHash: .string(phAnon)),
            expectedInstanceId: "inst_a",
            principalHash: phAnon,
            credentialPrincipal: "",
            nowMs: clock.now()
        )
        XCTAssertEqual(anonRec.principalHash, phAnon)
        for badPH in [phAlice, phOwner] {
            XCTAssertThrowsError(try StagedDeltaRecord.parseServerResponse(
                data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 3, principalHash: .string(badPH)),
                expectedInstanceId: "inst_a",
                principalHash: phAnon,
                credentialPrincipal: "",
                nowMs: clock.now()
            ))
        }

        // 2. Direct ownerDeviceId fence rejects mismatched or empty deviceId on peek/drain.
        let ownerRec = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 5, principalHash: .string(phAlice)),
            expectedInstanceId: "inst_a",
            principalHash: phOwner,
            credentialPrincipal: "human:owner",
            expectedStoreId: "default",
            nowMs: clock.now()
        )
        try cache.stageDelta(
            ownerRec,
            forPairingId: pairingA,
            etag: "W/\"d1\"",
            etagKey: "k1",
            nowMs: clock.now(),
            ownerPrincipalHash: phOwner,
            ownerDeviceId: "dev_1"
        )
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phOwner, expectedDeviceId: "dev_2", nowMs: clock.now()).isEmpty)
        XCTAssertTrue(try cache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phOwner, expectedDeviceId: "dev_2", nowMs: clock.now()).isEmpty)
        XCTAssertTrue(try cache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phOwner, expectedDeviceId: "", nowMs: clock.now()).isEmpty)
        let drained = try cache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phOwner, expectedDeviceId: "dev_1", nowMs: clock.now())
        XCTAssertEqual(drained.map(\.principalHash), [phAlice])

        // 3. Legacy on-disk entry (no ownerPrincipalHash/ownerDeviceId) fences on record.principalHash,
        //    while corrupt ownerPrincipalHash or ownerDeviceId entries are dropped fail-closed.
        let legacyRec = try StagedDeltaRecord.parseServerResponse(
            data: try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 5, headSeq: 6),
            expectedInstanceId: "inst_a",
            principalHash: phAlice,
            nowMs: clock.now()
        )
        let rawDisk = JSONValue.array([
            .object([
                "stagedAtMs": .int(clock.now()),
                "byteCount": .int(256),
                "record": legacyRec.toJSONValue(),
            ]),
            .object([
                "stagedAtMs": .int(clock.now()),
                "byteCount": .int(256),
                "ownerPrincipalHash": .string("NOT-HEX"),
                "record": legacyRec.toJSONValue(),
            ]),
            .object([
                "stagedAtMs": .int(clock.now()),
                "byteCount": .int(256),
                "ownerPrincipalHash": .string(phAlice),
                "ownerDeviceId": .int(7),
                "record": legacyRec.toJSONValue(),
            ]),
        ])
        let deltasURL = try cache.pairingDirectory(for: pairingA).appendingPathComponent("deltas.json")
        try rawDisk.encodeData().write(to: deltasURL)
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, expectedDeviceId: "dev_1", nowMs: clock.now()).map(\.headSeq),
            [6]
        )
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phBob, expectedDeviceId: "dev_1", nowMs: clock.now()).isEmpty)
    }

    func testOptionBWakeStagingHappyPathAndNSEMonolithIsolation() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let phAlice = PrincipalHash.compute("human:alice")
        try credStore.save(makeCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            serverURL: serverA,
            deviceId: "dev_a",
            principal: "human:alice",
            nowMs: clock.now()
        ))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Direct Store",
            principalHash: phAlice,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .wake,
            pushEnabled: true,
            storeId: "default",
            storeApiPrefix: "/api/v1",
            updatedAtMs: clock.now()
        ))

        let optionBDelta = try JSONValue.object([
            "v": .int(1),
            "instance_id": .string("inst_a"),
            "store_id": .string("default"),
            "store_uid": .string("uid-inst_a"),
            "schema_version": .int(3),
            "since_seq": .int(0),
            "head_seq": .int(12),
            "events_floor_seq": .int(0),
            "next_since": .int(12),
            "has_more": .bool(false),
            "truncated": .bool(false),
            "resync_required": .bool(false),
            "badges": .object([
                "unread": .int(3),
                "mentions": .int(1),
                "waiting": .int(0),
                "decide": .int(0),
            ]),
            "messages": .array([]),
            "threads": .array([]),
            "inbox": .array([]),
            "brief": .array([]),
            "events": .array([
                .object([
                    "seq": .int(12),
                    "kind": .string("edge.put"),
                    "target": .string("node:root-1"),
                    "payload": .object([
                        "kind": .string("replies_to"),
                        "src": .string("node:reply-1"),
                        "dst": .string("node:root-1"),
                    ]),
                ]),
            ]),
        ]).encodeData()

        let eventsPageResp = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_a1"),
                "acl_epoch": .int(2),
                "since_seq": .int(0),
                "head_seq": .int(12),
                "events_floor_seq": .int(0),
                "next_since": .int(12),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "resync_required": .bool(false),
                "events": .array([
                    .object([
                        "seq": .int(12),
                        "kind": .string("edge.put"),
                        "target": .string("node:root-1"),
                        "payload": .object([
                            "kind": .string("replies_to"),
                            "src": .string("node:reply-1"),
                            "dst": .string("node:root-1"),
                        ]),
                    ]),
                ]),
            ]),
        ]).encodeData()

        let incomingTreesResp = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_a1"),
                "acl_epoch": .int(2),
                "head_seq": .int(12),
                "trees": .array([
                    .object([
                        "root_id": .string("root-1"),
                        "result": .object([
                            "items": .array([
                                .object([
                                    "node": .object([
                                        "id": .string("reply-1"),
                                        "body": .object(["text": .string("hello from background")]),
                                    ]),
                                ]),
                            ]),
                            "has_more": .bool(false),
                        ]),
                        "etag": .string("W/\"query:uid-inst_a:v_alice:12:2:qh1\""),
                        "body_truncated": .bool(false),
                    ]),
                ]),
                "missing": .array([]),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "remaining_root_ids": .array([]),
            ]),
        ]).encodeData()

        let transport = BGTestHTTPTransport { req in
            if req.url.path == "/api/push/delta" {
                return HTTPResponse(statusCode: 200, headers: ["ETag": "W/\"d12\""], body: optionBDelta)
            }
            if req.url.path == "/api/v1/query", req.method == .post, let body = req.body {
                let parsed = try JSONValue.parse(data: body)
                if parsed.objectValue?["op"]?.stringValue == "events_page" {
                    return HTTPResponse(statusCode: 200, body: eventsPageResp)
                }
                if parsed.objectValue?["op"]?.stringValue == "incoming_trees" {
                    return HTTPResponse(statusCode: 200, body: incomingTreesResp)
                }
            }
            return HTTPResponse(statusCode: 404)
        }
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: transport),
            nowMs: { clock.now() }
        )
        let fetcher = BackgroundDeltaFetcher(
            transport: transport,
            tokenProvider: tokens,
            cache: cache,
            nowMs: { clock.now() }
        )

        // 1. .nseWake must NEVER issue POST /api/v1/query even when storeApiPrefix is set.
        let nseOutcome = await fetcher.fetch(
            pairingId: pairingA,
            trigger: .nseWake,
            environment: NetworkEnvironment(isSatisfied: true)
        )
        guard case let .staged(nseDelta, _) = nseOutcome else {
            return XCTFail("expected .nseWake staged, got \(nseOutcome)")
        }
        XCTAssertEqual(transport.requests().filter { $0.method == .post }.count, 0)
        XCTAssertNil(nseDelta.toJSONValue().objectValue?["stagedSyncJson"])

        // 2. .appRefresh on direct-store pairing pulls events_page + incoming_trees and stages stagedSyncJson.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        clock.advance(ms: 6 * 60_000)
        let appOutcome = await fetcher.fetch(
            pairingId: pairingA,
            trigger: .appRefresh,
            environment: NetworkEnvironment(isSatisfied: true),
            targetRootId: "node:pushed-root"
        )
        guard case let .staged(appDelta, _) = appOutcome else {
            return XCTFail("expected .appRefresh staged, got \(appOutcome)")
        }
        let postReqs = transport.requests().filter { $0.method == .post }
        XCTAssertEqual(postReqs.count, 2)
        XCTAssertEqual(postReqs.map(\.url.path), ["/api/v1/query", "/api/v1/query"])
        XCTAssertTrue(postReqs.allSatisfy { $0.headers[StoreHttpProtocol.protocolVersionHeader] == "2" })
        XCTAssertTrue(postReqs.allSatisfy { $0.allowsConstrainedNetworkAccess == false })
        let treeReqBody = try JSONValue.parse(data: try XCTUnwrap(postReqs[1].body))
        let sentRoots = treeReqBody.objectValue?["query"]?.objectValue?["root_ids"]?.arrayValue?.compactMap(\.stringValue)
        XCTAssertEqual(sentRoots, ["pushed-root", "root-1"])
        let sentExclusion = treeReqBody.objectValue?["query"]?.objectValue?["exclusion"]?.objectValue?["exclude_tags"]?.arrayValue?.compactMap(\.stringValue)
        XCTAssertEqual(sentExclusion, ["superseded"])
        XCTAssertEqual(treeReqBody.objectValue?["query"]?.objectValue?["limit"]?.safeInt64Value, 75)

        let wire = appDelta.toJSONValue().objectValue
        XCTAssertEqual(wire?["revEpoch"]?.stringValue, "ep_a1")
        XCTAssertEqual(wire?["aclEpoch"]?.safeInt64Value, 2)
        XCTAssertEqual(wire?["viewerScope"]?.stringValue, "v_alice")
        XCTAssertEqual(wire?["events"]?.arrayValue?.count, 1)
        XCTAssertFalse(appDelta.isEmptyPayload)
        XCTAssertTrue(appDelta.hasStagedSync)
        let rawSyncJson = try XCTUnwrap(wire?["stagedSyncJson"]?.stringValue)
        let syncVal = try JSONValue.parse(data: Data(rawSyncJson.utf8), maxBytes: ImpromptuConstants.maxStagedSyncBytes, rejectTier1Keys: true)
        XCTAssertEqual(syncVal.objectValue?["v"]?.safeInt64Value, 1)
        XCTAssertNotNil(syncVal.objectValue?["eventsPage"]?.objectValue)
        XCTAssertNotNil(syncVal.objectValue?["incomingTrees"]?.objectValue)
        let tq = syncVal.objectValue?["treeQuery"]?.objectValue
        XCTAssertEqual(tq?["limit"]?.safeInt64Value, 75)

        // 3. .nseE2EE never issues POST even when storeApiPrefix is set; stageDelta without allowStagedSync rejects stagedSyncJson.
        XCTAssertThrowsError(try cache.stageDelta(
            appDelta,
            forPairingId: pairingA,
            etag: nil,
            etagKey: nil,
            nowMs: clock.now(),
            ownerPrincipalHash: phAlice,
            ownerDeviceId: "dev_a",
            allowStagedSync: false
        ))
        clock.advance(ms: 10_000)
        let postCountBeforeE2EE = transport.requests().filter { $0.method == .post }.count
        let e2eeOutcome = await fetcher.fetch(
            pairingId: pairingA,
            trigger: .nseE2EE,
            environment: NetworkEnvironment(isSatisfied: true)
        )
        guard case let .staged(e2eeDelta, _) = e2eeOutcome else {
            return XCTFail("expected .nseE2EE staged, got \(e2eeOutcome)")
        }
        XCTAssertEqual(transport.requests().filter { $0.method == .post }.count, postCountBeforeE2EE)
        XCTAssertNil(e2eeDelta.stagedSyncJson)
        XCTAssertEqual(e2eeDelta.events.count, 1)
        XCTAssertFalse(e2eeDelta.isEmptyPayload)

        // 4. Monolith pairings (storeApiPrefix == nil or "") stay strictly on GET /api/push/delta with 0 POST calls.
        for monoPrefix in [nil as String?, "", "   ", "/"] {
            try cache.upsertProfile(PairingBackgroundProfile(
                pairingId: pairingA,
                instanceId: "inst_a",
                baseURL: serverA.baseURLString,
                localLabel: "Monolith",
                principalHash: phAlice,
                deviceId: "dev_a",
                routeId: "rt_a",
                pushMode: .wake,
                pushEnabled: true,
                storeId: "default",
                storeApiPrefix: monoPrefix,
                updatedAtMs: clock.now()
            ))
            try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
            clock.advance(ms: 65_000)
            try credStore.save(makeCredentials(
                pairingId: pairingA,
                instanceId: "inst_a",
                serverURL: serverA,
                deviceId: "dev_a",
                principal: "human:alice",
                nowMs: clock.now()
            ))
            let beforePosts = transport.requests().filter { $0.method == .post }.count
            let monoRes = await fetcher.fetch(
                pairingId: pairingA,
                trigger: .silentPush,
                environment: NetworkEnvironment(isSatisfied: true)
            )
            guard case let .staged(monoDelta, _) = monoRes else {
                return XCTFail("expected monolith silentPush staged, got \(monoRes)")
            }
            XCTAssertEqual(transport.requests().filter { $0.method == .post }.count, beforePosts)
            XCTAssertNil(monoDelta.stagedSyncJson)
        }

        // 5. fetchForSilentPush routes via ApnsImpEnvelope and stages Option B sync payload.
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Direct Store",
            principalHash: phAlice,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .wake,
            pushEnabled: true,
            storeId: "default",
            storeApiPrefix: "/api/v1",
            updatedAtMs: clock.now()
        ))
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        clock.advance(ms: 65_000)
        try credStore.save(makeCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            serverURL: serverA,
            deviceId: "dev_a",
            principal: "human:alice",
            nowMs: clock.now()
        ))
        let silentEnv = try XCTUnwrap(ApnsImpEnvelope.parse(userInfo: [
            "imp": ["v": 1, "mode": "silent", "rid": "rt_a", "mid": "mid-silent-1"],
        ]))
        let silentHit = await fetcher.fetchForSilentPush(
            envelope: silentEnv,
            environment: NetworkEnvironment(isSatisfied: true),
            targetRootId: "root-1"
        )
        XCTAssertEqual(silentHit?.pairingId, pairingA)
        if case let .staged(silentDelta, _) = silentHit?.outcome {
            XCTAssertTrue(silentDelta.hasStagedSync)
            XCTAssertEqual(silentDelta.viewerScope, "v_alice")
        } else {
            XCTFail("expected silent push staged, got \(String(describing: silentHit?.outcome))")
        }
    }

    func testOptionBTier1DepthByteCapAndMultiRecordMaxReplyBytesDrain() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let phAlice = PrincipalHash.compute("human:alice")
        try credStore.save(makeCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            serverURL: serverA,
            deviceId: "dev_a",
            principal: "human:alice",
            nowMs: clock.now()
        ))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Direct Store",
            principalHash: phAlice,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .wake,
            pushEnabled: true,
            storeId: "default",
            storeApiPrefix: "/api/v1",
            updatedAtMs: clock.now()
        ))

        let baseDeltaData = try makeDeltaJSON(
            instanceId: "inst_a",
            sinceSeq: 0,
            headSeq: 20,
            unread: 4,
            waiting: 2,
            messageBody: nil
        )
        let validEP = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_1"),
                "acl_epoch": .int(1),
                "since_seq": .int(0),
                "head_seq": .int(20),
                "events_floor_seq": .int(0),
                "next_since": .int(20),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "resync_required": .bool(false),
                "events": .array([
                    .object([
                        "seq": .int(20),
                        "kind": .string("edge.put"),
                        "payload": .object(["kind": .string("replies_to"), "dst": .string("node:r1")]),
                    ]),
                ]),
            ]),
        ]).encodeData()

        // 1. Tier-1 forbidden key in incoming_trees drops only stagedSyncJson and preserves base delta & badges.
        let tier1Tree = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_1"),
                "acl_epoch": .int(1),
                "head_seq": .int(20),
                "trees": .array([
                    .object([
                        "root_id": .string("r1"),
                        "result": .object([
                            "items": .array([
                                .object(["access_token": .string("leaked-secret")]),
                            ]),
                            "has_more": .bool(false),
                        ]),
                        "etag": .string("W/\"query:uid-inst_a:v_a:20:1:q1\""),
                        "body_truncated": .bool(false),
                    ]),
                ]),
                "missing": .array([]),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "remaining_root_ids": .array([]),
            ]),
        ]).encodeData()

        let transport = BGTestHTTPTransport { req in
            if req.url.path == "/api/push/delta" {
                return HTTPResponse(statusCode: 200, body: baseDeltaData)
            }
            if req.url.path == "/api/v1/query", let body = req.body {
                let parsed = try JSONValue.parse(data: body)
                if parsed.objectValue?["op"]?.stringValue == "events_page" {
                    return HTTPResponse(statusCode: 200, body: validEP)
                }
                return HTTPResponse(statusCode: 200, body: tier1Tree)
            }
            return HTTPResponse(statusCode: 404)
        }
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: transport),
            nowMs: { clock.now() }
        )
        let fetcher = BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() })
        let t1Res = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case let .staged(t1Delta, t1Badge) = t1Res else {
            return XCTFail("expected base delta preserved on Tier-1 key rejection, got \(t1Res)")
        }
        XCTAssertNil(t1Delta.stagedSyncJson)
        XCTAssertEqual(t1Delta.headSeq, 20)
        XCTAssertEqual(t1Delta.badges.unread, 4)
        XCTAssertEqual(t1Badge, 6)

        // 2. Depth > maxEnvelopeDepth (16) in events_page drops only stagedSyncJson and preserves base delta.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        clock.advance(ms: 6 * 60_000)
        var deep: JSONValue = .string("leaf")
        for _ in 0..<20 { deep = .object(["n": deep]) }
        let deepEP = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_1"),
                "acl_epoch": .int(1),
                "since_seq": .int(0),
                "head_seq": .int(20),
                "events_floor_seq": .int(0),
                "next_since": .int(20),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "resync_required": .bool(false),
                "events": .array([.object(["seq": .int(20), "payload": deep])]),
            ]),
        ]).encodeData()
        transport.setHandler { req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: baseDeltaData) }
            return HTTPResponse(statusCode: 200, body: deepEP)
        }
        let deepRes = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case let .staged(deepDelta, _) = deepRes else {
            return XCTFail("expected base delta preserved on deep JSON, got \(deepRes)")
        }
        XCTAssertNil(deepDelta.stagedSyncJson)
        XCTAssertEqual(deepDelta.badges.unread, 4)

        // 3. Oversized (> 256 KiB) events_page drops only stagedSyncJson and preserves base delta.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        clock.advance(ms: 6 * 60_000)
        let hugeEP = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_1"),
                "acl_epoch": .int(1),
                "since_seq": .int(0),
                "head_seq": .int(20),
                "events_floor_seq": .int(0),
                "next_since": .int(20),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "resync_required": .bool(false),
                "events": .array([
                    .object(["seq": .int(20), "blob": .string(String(repeating: "x", count: 270 * 1024))]),
                ]),
            ]),
        ]).encodeData()
        transport.setHandler { req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: baseDeltaData) }
            return HTTPResponse(statusCode: 200, body: hugeEP)
        }
        let hugeRes = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case let .staged(hugeDelta, _) = hugeRes else {
            return XCTFail("expected base delta preserved on oversized sync, got \(hugeRes)")
        }
        XCTAssertNil(hugeDelta.stagedSyncJson)
        XCTAssertEqual(hugeDelta.headSeq, 20)

        // 4. Multi-record drainStagedDeltas stays strictly within maxReplyBytes (with JSON-escaping overhead)
        //    and leaves remaining records queued for subsequent drains.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        let escapingSync = try JSONValue.object([
            "v": .int(1),
            "eventsPage": .object([
                "pad": .string(String(repeating: "\"", count: 80_000)),
            ]),
        ]).encodeString()
        // Raw UTF-8 is ~160 KiB because quotes are escaped once inside escapingSync; encoding it
        // inside StagedDeltaRecord escapes quotes/backslashes again (~320 KiB encoded record),
        // which still fits in maxStagedDeltaReplyBytes (528 KiB) and validates cleanly.
        XCTAssertLessThanOrEqual(escapingSync.utf8.count, ImpromptuConstants.maxStagedSyncBytes)
        let recEscaping = StagedDeltaRecord(
            instanceId: "inst_a",
            principalHash: phAlice,
            storeId: "default",
            storeUid: "uid-inst_a",
            schemaVersion: 3,
            revEpoch: "ep_1",
            aclEpoch: 1,
            sinceSeq: 0,
            headSeq: 21,
            eventsFloorSeq: 0,
            badges: BackgroundBadges(unread: 1, mentions: 0, waiting: 0, decide: 0),
            stagedSyncJson: escapingSync,
            tsMs: clock.now()
        )
        let recEscapingBytes = try recEscaping.toJSONValue().encodeData().count
        XCTAssertGreaterThan(recEscapingBytes, ImpromptuConstants.maxStagedSyncBytes)
        XCTAssertLessThanOrEqual(recEscapingBytes, cache.maxStagedSyncRecordBytes)
        try cache.stageDelta(recEscaping, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        let drainedEscaping = try cache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: ImpromptuConstants.maxStagedDeltaReplyBytes,
            nowMs: clock.now()
        )
        XCTAssertEqual(drainedEscaping.map(\.headSeq), [21])
        try JSONValue.object(["deltas": .array(drainedEscaping.map { $0.toJSONValue() })])
            .validate(maxBytes: ImpromptuConstants.maxStagedDeltaReplyBytes, rejectTier1Keys: true)

        // Stage two records whose combined encoded size fits in 512 KiB cache or custom reply budget.
        let largeCache = AppGroupDeltaCache(rootURL: try makeTempDir(), maxEntries: 8, maxTotalBytes: 512 * 1024)
        let smallSyncA = "{\"v\":1,\"eventsPage\":{\"pad\":\"\(String(repeating: "a", count: 180_000))\"}}"
        let smallSyncB = "{\"v\":1,\"eventsPage\":{\"pad\":\"\(String(repeating: "b", count: 180_000))\"}}"
        let dA = StagedDeltaRecord(
            instanceId: "inst_a", principalHash: phAlice, storeId: "default",
            sinceSeq: 0, headSeq: 31, eventsFloorSeq: 0,
            badges: BackgroundBadges(unread: 1, mentions: 0, waiting: 0, decide: 0),
            stagedSyncJson: smallSyncA, tsMs: clock.now()
        )
        let dB = StagedDeltaRecord(
            instanceId: "inst_a", principalHash: phAlice, storeId: "default",
            sinceSeq: 31, headSeq: 32, eventsFloorSeq: 0,
            badges: BackgroundBadges(unread: 2, mentions: 0, waiting: 0, decide: 0),
            stagedSyncJson: smallSyncB, tsMs: clock.now() + 1
        )
        try largeCache.stageDelta(dA, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        try largeCache.stageDelta(dB, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)

        // Drain with a 250 KiB reply cap -> returns page 1 (dA) leaving dB queued for page 2.
        let page1 = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: 250 * 1024,
            nowMs: clock.now()
        )
        XCTAssertEqual(page1.map(\.headSeq), [31])
        let reply1 = JSONValue.object(["deltas": .array(page1.map { $0.toJSONValue() })])
        try reply1.validate(maxBytes: 250 * 1024, rejectTier1Keys: true)

        let page2 = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: 250 * 1024,
            nowMs: clock.now()
        )
        XCTAssertEqual(page2.map(\.headSeq), [32])
        let reply2 = JSONValue.object(["deltas": .array(page2.map { $0.toJSONValue() })])
        try reply2.validate(maxBytes: 250 * 1024, rejectTier1Keys: true)
        XCTAssertTrue(try largeCache.drainStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).isEmpty)

        // Single record exceeding maxReplyBytes drops only stagedSyncJson and still passes reply.validate.
        try largeCache.stageDelta(dA, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        let strippedPage = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: 16 * 1024,
            nowMs: clock.now()
        )
        XCTAssertEqual(strippedPage.map(\.headSeq), [31])
        XCTAssertNil(strippedPage.first?.stagedSyncJson)
        XCTAssertEqual(strippedPage.first?.badges.unread, 1)
        try JSONValue.object(["deltas": .array(strippedPage.map { $0.toJSONValue() })])
            .validate(maxBytes: 16 * 1024, rejectTier1Keys: true)

        // Exact `{"deltas":[]}` (13-byte) wrapper boundary for single- and multi-record drains.
        XCTAssertEqual(try JSONValue.object(["deltas": .array([])]).encodeData().count, 13)
        let dABytes = try dA.toJSONValue().encodeData().count
        let dBBytes = try dB.toJSONValue().encodeData().count

        // Single record at recordBytes + 12 must strip stagedSyncJson so reply.validate succeeds.
        try largeCache.stageDelta(dA, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        let singleTight = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: dABytes + 12,
            nowMs: clock.now()
        )
        XCTAssertEqual(singleTight.map(\.headSeq), [31])
        XCTAssertNil(singleTight.first?.stagedSyncJson)
        XCTAssertEqual(singleTight.first?.badges.unread, 1)
        let singleTightReply = JSONValue.object(["deltas": .array(singleTight.map { $0.toJSONValue() })])
        XCTAssertNoThrow(try singleTightReply.validate(maxBytes: dABytes + 12, rejectTier1Keys: true))

        // Single record at recordBytes + 13 must drain intact and match exact reply byte count.
        try largeCache.stageDelta(dA, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        let singleExact = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: dABytes + 13,
            nowMs: clock.now()
        )
        XCTAssertEqual(singleExact.map(\.headSeq), [31])
        XCTAssertEqual(singleExact.first?.stagedSyncJson, smallSyncA)
        let singleExactReply = JSONValue.object(["deltas": .array(singleExact.map { $0.toJSONValue() })])
        XCTAssertEqual(try singleExactReply.encodeData().count, dABytes + 13)
        XCTAssertNoThrow(try singleExactReply.validate(maxBytes: dABytes + 13, rejectTier1Keys: true))

        // Two records at (dA + "," + dB) + 12 must defer dB intact; + 13 drains both intact.
        let pairPayloadBytes = dABytes + 1 + dBBytes
        try largeCache.stageDelta(dA, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        try largeCache.stageDelta(dB, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        let pairTight1 = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: pairPayloadBytes + 12,
            nowMs: clock.now()
        )
        XCTAssertEqual(pairTight1.map(\.headSeq), [31])
        XCTAssertEqual(pairTight1.first?.stagedSyncJson, smallSyncA)
        let pairTightReply1 = JSONValue.object(["deltas": .array(pairTight1.map { $0.toJSONValue() })])
        XCTAssertNoThrow(try pairTightReply1.validate(maxBytes: pairPayloadBytes + 12, rejectTier1Keys: true))
        let pairTight2 = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: dBBytes + 13,
            nowMs: clock.now()
        )
        XCTAssertEqual(pairTight2.map(\.headSeq), [32])
        XCTAssertEqual(pairTight2.first?.stagedSyncJson, smallSyncB)

        try largeCache.stageDelta(dA, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        try largeCache.stageDelta(dB, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), allowStagedSync: true)
        let pairExact = try largeCache.drainStagedDeltas(
            forPairingId: pairingA,
            expectedInstanceId: "inst_a",
            expectedPrincipalHash: phAlice,
            maxReplyBytes: pairPayloadBytes + 13,
            nowMs: clock.now()
        )
        XCTAssertEqual(pairExact.map(\.headSeq), [31, 32])
        XCTAssertEqual(pairExact.compactMap(\.stagedSyncJson), [smallSyncA, smallSyncB])
        let pairExactReply = JSONValue.object(["deltas": .array(pairExact.map { $0.toJSONValue() })])
        XCTAssertEqual(try pairExactReply.encodeData().count, pairPayloadBytes + 13)
        XCTAssertNoThrow(try pairExactReply.validate(maxBytes: pairPayloadBytes + 13, rejectTier1Keys: true))
    }

    func testOptionBGuardsForegroundCancellationFenceResync401AndCrossPairingWipe() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let serverB = try NormalizedServerURL.parse("https://b.example.com")
        let phAlice = PrincipalHash.compute("human:alice")
        let phBob = PrincipalHash.compute("human:bob")

        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", principal: "human:alice", nowMs: clock.now()))
        try credStore.save(makeCredentials(pairingId: pairingB, instanceId: "inst_b", serverURL: serverB, deviceId: "dev_b", principal: "human:bob", nowMs: clock.now()))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, localLabel: "A",
            principalHash: phAlice, deviceId: "dev_a", routeId: "rt_a", pushMode: .wake, pushEnabled: true,
            storeId: "default", storeApiPrefix: "/api/v1", updatedAtMs: clock.now()
        ))
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingB, instanceId: "inst_b", baseURL: serverB.baseURLString, localLabel: "B",
            principalHash: phBob, deviceId: "dev_b", routeId: "rt_b", pushMode: .wake, pushEnabled: true,
            storeId: "default", storeApiPrefix: "/api/v1", updatedAtMs: clock.now()
        ))

        let deltaA = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 0, headSeq: 10, unread: 2, messageBody: nil)
        let deltaB = try makeDeltaJSON(instanceId: "inst_b", sinceSeq: 0, headSeq: 5, unread: 1, messageBody: "keep-b")
        let recB = try StagedDeltaRecord.parseServerResponse(data: deltaB, expectedInstanceId: "inst_b", principalHash: phBob, nowMs: clock.now())
        try cache.stageDelta(recB, forPairingId: pairingB, etag: nil, etagKey: nil, nowMs: clock.now(), ownerPrincipalHash: phBob, ownerDeviceId: "dev_b")

        let transport = BGTestHTTPTransport { req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: deltaA) }
            return HTTPResponse(statusCode: 500)
        }
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: transport),
            nowMs: { clock.now() }
        )
        let fetcher = BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() })

        // 1. Expensive network & active foreground Zone B skip full-payload POST pull (0 POSTs).
        let expRes = await fetcher.fetch(
            pairingId: pairingA,
            trigger: .appRefresh,
            environment: NetworkEnvironment(isSatisfied: true, isExpensive: true)
        )
        guard case let .staged(expDelta, _) = expRes else { return XCTFail("expected staged on expensive, got \(expRes)") }
        XCTAssertNil(expDelta.stagedSyncJson)
        XCTAssertEqual(transport.requests().filter { $0.method == .post }.count, 0)

        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        clock.advance(ms: 6 * 60_000)
        let fgRes = await fetcher.fetch(
            pairingId: pairingA,
            trigger: .silentPush,
            environment: NetworkEnvironment(isSatisfied: true),
            skipFullPayloadSync: true
        )
        guard case let .staged(fgDelta, _) = fgRes else { return XCTFail("expected staged on foreground skip, got \(fgRes)") }
        XCTAssertNil(fgDelta.stagedSyncJson)
        XCTAssertEqual(transport.requests().filter { $0.method == .post }.count, 0)

        // Low-power, constrained, and low-storage skip cleanly with 0 POSTs.
        clock.advance(ms: 6 * 60_000)
        let lpOutcome = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true, isLowPowerMode: true))
        XCTAssertEqual(lpOutcome, .skipped(.lowPower))
        let ldOutcome = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true, isConstrained: true))
        XCTAssertEqual(ldOutcome, .skipped(.lowData))
        let lsOutcome = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true, availableStorageBytes: 1024))
        XCTAssertEqual(lsOutcome, .skipped(.lowStorage))
        XCTAssertEqual(transport.requests().filter { $0.method == .post }.count, 0)

        // 2. Task cancellation aborts cleanly with zero partial/corrupt files.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        clock.advance(ms: 6 * 60_000)
        let cancelledTask = Task {
            await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        }
        cancelledTask.cancel()
        let cancelOutcome = await cancelledTask.value
        XCTAssertEqual(cancelOutcome, .failed("cancelled"))
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, expectedDeviceId: "dev_a", nowMs: clock.now()).isEmpty)

        // 3. resync_required & rev_epoch/acl_epoch/store_uid mismatch defer to foreground reopen without downgrading head_seq.
        let initialEP = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_v1"),
                "acl_epoch": .int(5),
                "since_seq": .int(0),
                "head_seq": .int(10),
                "events_floor_seq": .int(0),
                "next_since": .int(10),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "resync_required": .bool(false),
                "events": .array([.object(["seq": .int(10), "kind": .string("node.put")])]),
            ]),
        ]).encodeData()
        transport.setHandler { req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: deltaA) }
            return HTTPResponse(statusCode: 200, body: initialEP)
        }
        clock.advance(ms: 6 * 60_000)
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", principal: "human:alice", nowMs: clock.now()))
        let seededRes = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case let .staged(seededDelta, _) = seededRes else { return XCTFail("expected seeded, got \(seededRes)") }
        XCTAssertEqual(seededDelta.revEpoch, "ep_v1")
        XCTAssertEqual(seededDelta.aclEpoch, 5)

        // Next wake: server reports rev_epoch changed to ep_v2 with head_seq 8 (older) -> defer resync, headSeq stays >= 10.
        let deltaA12 = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 10, headSeq: 12, unread: 3, messageBody: nil)
        let rotatedEP = try JSONValue.object([
            "result": .object([
                "store_uid": .string("uid-inst_a"),
                "schema_version": .int(3),
                "rev_epoch": .string("ep_v2"),
                "acl_epoch": .int(5),
                "since_seq": .int(10),
                "head_seq": .int(8),
                "events_floor_seq": .int(0),
                "next_since": .int(8),
                "has_more": .bool(false),
                "truncated": .bool(false),
                "resync_required": .bool(true),
                "events": .array([]),
            ]),
        ]).encodeData()
        transport.setHandler { req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: deltaA12) }
            return HTTPResponse(statusCode: 200, body: rotatedEP)
        }
        clock.advance(ms: 6 * 60_000)
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", principal: "human:alice", nowMs: clock.now()))
        let resyncOutcome = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case let .staged(resyncDelta, _) = resyncOutcome else { return XCTFail("expected deferred resync, got \(resyncOutcome)") }
        XCTAssertTrue(resyncDelta.resyncRequired)
        XCTAssertNil(resyncDelta.stagedSyncJson)
        XCTAssertEqual(resyncDelta.headSeq, 12)
        XCTAssertGreaterThanOrEqual(try cache.cursor(forPairingId: pairingA).sinceSeq, 12)

        // 4. 401 on sync POST after failed Bearer refresh wipes pairingA's staged deltas only, leaving pairingB intact.
        let deltaA15 = try makeDeltaJSON(instanceId: "inst_a", sinceSeq: 12, headSeq: 15, unread: 4, messageBody: nil)
        transport.setHandler { req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: deltaA15) }
            if req.url.path == "/api/v1/query" { return HTTPResponse(statusCode: 401) }
            if req.url.path == "/api/auth/token" { return HTTPResponse(statusCode: 401) }
            return HTTPResponse(statusCode: 404)
        }
        clock.advance(ms: 6 * 60_000)
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", principal: "human:alice", nowMs: clock.now()))
        let auth401 = await fetcher.fetch(pairingId: pairingA, trigger: .appRefresh, environment: NetworkEnvironment(isSatisfied: true))
        guard case .authFailed = auth401 else { return XCTFail("expected authFailed on 401 sync POST, got \(auth401)") }
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, expectedDeviceId: "dev_a", nowMs: clock.now()).isEmpty)
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingB, expectedInstanceId: "inst_b", expectedPrincipalHash: phBob, expectedDeviceId: "dev_b", nowMs: clock.now()).map(\.headSeq),
            [5]
        )

        // 5. Concurrent clearStagedDeltas mid-flight prevents stale in-flight write for pairingA.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, localLabel: "A",
            principalHash: phAlice, deviceId: "dev_a", routeId: "rt_a", pushMode: .wake, pushEnabled: true,
            storeId: "default", storeApiPrefix: "/api/v1", updatedAtMs: clock.now()
        ))
        clock.advance(ms: 6 * 60_000)
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", principal: "human:alice", nowMs: clock.now()))
        transport.setHandler { [cache, pairingA] req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: deltaA) }
            if req.url.path == "/api/v1/query" {
                try? cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
                return HTTPResponse(statusCode: 200, body: initialEP)
            }
            return HTTPResponse(statusCode: 404)
        }
        let raceOutcome = await fetcher.fetch(pairingId: pairingA, trigger: .silentPush, environment: NetworkEnvironment(isSatisfied: true))
        XCTAssertEqual(raceOutcome, .skipped(.missingProfile))
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, expectedDeviceId: "dev_a", nowMs: clock.now()).isEmpty)
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingB, expectedInstanceId: "inst_b", expectedPrincipalHash: phBob, expectedDeviceId: "dev_b", nowMs: clock.now()).map(\.headSeq),
            [5]
        )

        // 6. Concurrent deviceId rotation mid-flight drops stale in-flight response without writing old bytes.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, localLabel: "A",
            principalHash: phAlice, deviceId: "dev_a", routeId: "rt_a", pushMode: .wake, pushEnabled: true,
            storeId: "default", storeApiPrefix: "/api/v1", updatedAtMs: clock.now()
        ))
        clock.advance(ms: 65_000)
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", principal: "human:alice", nowMs: clock.now()))
        transport.setHandler { [cache, pairingA, serverA, phAlice, clock] req in
            if req.url.path == "/api/push/delta" { return HTTPResponse(statusCode: 200, body: deltaA) }
            if req.url.path == "/api/v1/query" {
                try? cache.upsertProfile(PairingBackgroundProfile(
                    pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, localLabel: "A",
                    principalHash: phAlice, deviceId: "dev_a_rotated", routeId: "rt_a", pushMode: .wake, pushEnabled: true,
                    storeId: "default", storeApiPrefix: "/api/v1", updatedAtMs: clock.now()
                ))
                return HTTPResponse(statusCode: 200, body: initialEP)
            }
            return HTTPResponse(statusCode: 404)
        }
        let rotOutcome = await fetcher.fetch(pairingId: pairingA, trigger: .silentPush, environment: NetworkEnvironment(isSatisfied: true))
        XCTAssertEqual(rotOutcome, .skipped(.missingProfile))
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, expectedDeviceId: "dev_a_rotated", nowMs: clock.now()).isEmpty)
        XCTAssertTrue(try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, expectedDeviceId: "dev_a", nowMs: clock.now()).isEmpty)
    }

    func testOptionBResyncRecoveryAfterFenceAndPostDrainStoreUidRotation() async throws {
        let clock = BGTestClock()
        let cache = AppGroupDeltaCache(rootURL: try makeTempDir())
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let phAlice = PrincipalHash.compute("human:alice")

        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA, instanceId: "inst_a", baseURL: serverA.baseURLString, localLabel: "A",
            principalHash: phAlice, deviceId: "dev_a", routeId: "rt_a", pushMode: .wake, pushEnabled: true,
            storeId: "default", storeApiPrefix: "/api/v1", updatedAtMs: clock.now()
        ))

        let transport = BGTestHTTPTransport { _ in HTTPResponse(statusCode: 500) }
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: transport),
            nowMs: { clock.now() }
        )
        let fetcher = BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() })

        // Mirrors store_http query_sync.rs: rejects mismatched rev_epoch/acl_epoch with resync_required.
        func installServer(
            storeUid: String,
            schemaVersion: Int64 = 3,
            revEpoch: String,
            aclEpoch: Int64,
            viewerScope: String,
            sinceSeq: Int64,
            headSeq: Int64,
            deltaResyncRequired: Bool = false
        ) throws {
            let deltaData = try makeDeltaJSON(
                instanceId: "inst_a",
                sinceSeq: sinceSeq,
                headSeq: headSeq,
                unread: 2,
                resyncRequired: deltaResyncRequired,
                messageBody: nil,
                storeUid: storeUid
            )
            let okEP = try JSONValue.object([
                "result": .object([
                    "store_uid": .string(storeUid),
                    "schema_version": .int(schemaVersion),
                    "rev_epoch": .string(revEpoch),
                    "acl_epoch": .int(aclEpoch),
                    "since_seq": .int(sinceSeq),
                    "head_seq": .int(headSeq),
                    "events_floor_seq": .int(0),
                    "next_since": .int(headSeq),
                    "has_more": .bool(false),
                    "truncated": .bool(false),
                    "resync_required": .bool(false),
                    "events": .array([
                        .object([
                            "seq": .int(headSeq),
                            "kind": .string("edge.put"),
                            "target": .string("node:root-1"),
                            "payload": .object([
                                "kind": .string("replies_to"),
                                "src": .string("node:reply-\(headSeq)"),
                                "dst": .string("node:root-1"),
                            ]),
                        ]),
                    ]),
                ]),
            ]).encodeData()
            let resyncEP = try JSONValue.object([
                "result": .object([
                    "store_uid": .string(storeUid),
                    "schema_version": .int(schemaVersion),
                    "rev_epoch": .string(revEpoch),
                    "acl_epoch": .int(aclEpoch),
                    "since_seq": .int(sinceSeq),
                    "head_seq": .int(headSeq),
                    "events_floor_seq": .int(0),
                    "next_since": .int(headSeq),
                    "has_more": .bool(false),
                    "truncated": .bool(false),
                    "resync_required": .bool(true),
                    "events": .array([]),
                ]),
            ]).encodeData()
            let okIT = try JSONValue.object([
                "result": .object([
                    "store_uid": .string(storeUid),
                    "schema_version": .int(schemaVersion),
                    "rev_epoch": .string(revEpoch),
                    "acl_epoch": .int(aclEpoch),
                    "head_seq": .int(headSeq),
                    "trees": .array([
                        .object([
                            "root_id": .string("root-1"),
                            "result": .object(["items": .array([]), "has_more": .bool(false)]),
                            "etag": .string("W/\"query:\(storeUid):\(viewerScope):\(headSeq):\(aclEpoch):qh\(headSeq)\""),
                            "body_truncated": .bool(false),
                        ]),
                    ]),
                    "missing": .array([]),
                    "has_more": .bool(false),
                    "truncated": .bool(false),
                    "remaining_root_ids": .array([]),
                ]),
            ]).encodeData()
            transport.setHandler { req in
                if req.url.path == "/api/push/delta" {
                    return HTTPResponse(statusCode: 200, body: deltaData)
                }
                if req.url.path == "/api/v1/query", req.method == .post, let body = req.body {
                    let parsed = try JSONValue.parse(data: body)
                    let op = parsed.objectValue?["op"]?.stringValue
                    if op == "events_page" {
                        let q = parsed.objectValue?["query"]?.objectValue
                        let reqRe = q?["rev_epoch"]?.stringValue
                        let reqAcl = q?["acl_epoch"]?.safeInt64Value
                        if (reqRe != nil && reqRe != revEpoch) || (reqAcl != nil && reqAcl != aclEpoch) {
                            return HTTPResponse(statusCode: 200, body: resyncEP)
                        }
                        return HTTPResponse(statusCode: 200, body: okEP)
                    }
                    if op == "incoming_trees" {
                        return HTTPResponse(statusCode: 200, body: okIT)
                    }
                }
                return HTTPResponse(statusCode: 404)
            }
        }

        func runWake(trigger: BackgroundRefreshTrigger = .appRefresh) async throws -> (StagedDeltaRecord, [HTTPRequest]) {
            clock.advance(ms: 6 * 60_000)
            try credStore.save(makeCredentials(
                pairingId: pairingA, instanceId: "inst_a", serverURL: serverA,
                deviceId: "dev_a", principal: "human:alice", nowMs: clock.now()
            ))
            let before = transport.requests().count
            let outcome = await fetcher.fetch(
                pairingId: pairingA,
                trigger: trigger,
                environment: NetworkEnvironment(isSatisfied: true)
            )
            let newReqs = Array(transport.requests().dropFirst(before))
            guard case let .staged(delta, _) = outcome else {
                XCTFail("expected staged outcome, got \(outcome)")
                throw BackgroundCacheError.invalidDelta("unexpected outcome")
            }
            return (delta, newReqs)
        }

        func drainAll() throws -> [StagedDeltaRecord] {
            try cache.drainStagedDeltas(
                forPairingId: pairingA,
                expectedInstanceId: "inst_a",
                expectedPrincipalHash: phAlice,
                expectedDeviceId: "dev_a",
                nowMs: clock.now()
            )
        }

        func eventsPageQuery(in reqs: [HTTPRequest]) throws -> [String: JSONValue]? {
            for req in reqs where req.method == .post && req.url.path == "/api/v1/query" {
                guard let body = req.body else { continue }
                let parsed = try JSONValue.parse(data: body)
                if parsed.objectValue?["op"]?.stringValue == "events_page" {
                    return parsed.objectValue?["query"]?.objectValue
                }
            }
            return nil
        }

        // 1. Seed initial Option B cursor fences (ep_v1, acl 5, v_alice_1, head 10) and drain.
        try installServer(storeUid: "uid-inst_a", revEpoch: "ep_v1", aclEpoch: 5, viewerScope: "v_alice_1", sinceSeq: 0, headSeq: 10)
        let (seed, _) = try await runWake()
        XCTAssertNotNil(seed.stagedSyncJson)
        XCTAssertEqual(seed.revEpoch, "ep_v1")
        XCTAssertEqual(seed.aclEpoch, 5)
        XCTAssertEqual(seed.viewerScope, "v_alice_1")
        XCTAssertEqual(try drainAll().map(\.headSeq), [10])

        // 2. rev_epoch rotation defers resync, clears cursor fences, and recovers on the next wake after drain.
        try installServer(storeUid: "uid-inst_a", revEpoch: "ep_v2", aclEpoch: 5, viewerScope: "v_alice_1", sinceSeq: 10, headSeq: 12)
        let (revResync, _) = try await runWake(trigger: .silentPush)
        XCTAssertTrue(revResync.resyncRequired)
        XCTAssertNil(revResync.stagedSyncJson)
        XCTAssertNil(revResync.revEpoch)
        XCTAssertNil(revResync.aclEpoch)
        XCTAssertNil(revResync.viewerScope)
        let curAfterRevResync = try cache.cursor(forPairingId: pairingA)
        XCTAssertEqual(curAfterRevResync.sinceSeq, 12)
        XCTAssertNil(curAfterRevResync.revEpoch)
        XCTAssertNil(curAfterRevResync.aclEpoch)
        XCTAssertNil(curAfterRevResync.viewerScope)
        XCTAssertEqual(try drainAll().map(\.headSeq), [12])

        try installServer(storeUid: "uid-inst_a", revEpoch: "ep_v2", aclEpoch: 5, viewerScope: "v_alice_1", sinceSeq: 12, headSeq: 14)
        let (revRecovered, revReqs) = try await runWake()
        let revQ = try eventsPageQuery(in: revReqs)
        XCTAssertEqual(revQ?["since_seq"]?.safeInt64Value, 12)
        XCTAssertNil(revQ?["rev_epoch"])
        XCTAssertNil(revQ?["acl_epoch"])
        XCTAssertFalse(revRecovered.resyncRequired)
        XCTAssertNotNil(revRecovered.stagedSyncJson)
        XCTAssertEqual(revRecovered.revEpoch, "ep_v2")
        XCTAssertEqual(revRecovered.aclEpoch, 5)
        XCTAssertEqual(revRecovered.viewerScope, "v_alice_1")
        XCTAssertEqual(try drainAll().map(\.headSeq), [14])

        // 3. acl_epoch bump defers resync, clears cursor fences, and recovers on the next wake after drain.
        try installServer(storeUid: "uid-inst_a", revEpoch: "ep_v2", aclEpoch: 6, viewerScope: "v_alice_1", sinceSeq: 14, headSeq: 15)
        let (aclResync, _) = try await runWake()
        XCTAssertTrue(aclResync.resyncRequired)
        XCTAssertNil(aclResync.stagedSyncJson)
        XCTAssertEqual(try drainAll().map(\.headSeq), [15])

        try installServer(storeUid: "uid-inst_a", revEpoch: "ep_v2", aclEpoch: 6, viewerScope: "v_alice_1", sinceSeq: 15, headSeq: 16)
        let (aclRecovered, aclReqs) = try await runWake(trigger: .silentPush)
        let aclQ = try eventsPageQuery(in: aclReqs)
        XCTAssertNil(aclQ?["rev_epoch"])
        XCTAssertNil(aclQ?["acl_epoch"])
        XCTAssertFalse(aclRecovered.resyncRequired)
        XCTAssertNotNil(aclRecovered.stagedSyncJson)
        XCTAssertEqual(aclRecovered.aclEpoch, 6)
        XCTAssertEqual(try drainAll().map(\.headSeq), [16])

        // 4. viewer_scope rotation defers resync, clears cursor viewerScope, and recovers on the next wake.
        try installServer(storeUid: "uid-inst_a", revEpoch: "ep_v2", aclEpoch: 6, viewerScope: "v_alice_2", sinceSeq: 16, headSeq: 17)
        let (vsResync, _) = try await runWake()
        XCTAssertTrue(vsResync.resyncRequired)
        XCTAssertNil(vsResync.stagedSyncJson)
        XCTAssertNil(try cache.cursor(forPairingId: pairingA).viewerScope)
        XCTAssertEqual(try drainAll().map(\.headSeq), [17])

        try installServer(storeUid: "uid-inst_a", revEpoch: "ep_v2", aclEpoch: 6, viewerScope: "v_alice_2", sinceSeq: 17, headSeq: 18)
        let (vsRecovered, _) = try await runWake()
        XCTAssertFalse(vsRecovered.resyncRequired)
        XCTAssertNotNil(vsRecovered.stagedSyncJson)
        XCTAssertEqual(vsRecovered.viewerScope, "v_alice_2")
        XCTAssertEqual(try drainAll().map(\.headSeq), [18])

        // 5. Post-drain store_uid rotation with lower head_seq resets sinceSeq & fences, and next wake stages sync.
        try installServer(
            storeUid: "uid-inst_a2", revEpoch: "ep_new_1", aclEpoch: 1, viewerScope: "v_alice_3",
            sinceSeq: 18, headSeq: 3, deltaResyncRequired: true
        )
        let (uidResync, uidResyncReqs) = try await runWake()
        XCTAssertTrue(uidResync.resyncRequired)
        XCTAssertEqual(uidResync.headSeq, 3)
        XCTAssertEqual(uidResyncReqs.filter { $0.method == .post }.count, 0)
        let curAfterUid = try cache.cursor(forPairingId: pairingA)
        XCTAssertEqual(curAfterUid.storeUid, "uid-inst_a2")
        XCTAssertEqual(curAfterUid.sinceSeq, 3)
        XCTAssertNil(curAfterUid.revEpoch)
        XCTAssertNil(curAfterUid.aclEpoch)
        XCTAssertNil(curAfterUid.viewerScope)
        XCTAssertEqual(try drainAll().map(\.headSeq), [3])

        try installServer(storeUid: "uid-inst_a2", revEpoch: "ep_new_1", aclEpoch: 1, viewerScope: "v_alice_3", sinceSeq: 3, headSeq: 5)
        let (uidRecovered, uidReqs) = try await runWake(trigger: .silentPush)
        let uidQ = try eventsPageQuery(in: uidReqs)
        XCTAssertEqual(uidQ?["since_seq"]?.safeInt64Value, 3)
        XCTAssertNil(uidQ?["rev_epoch"])
        XCTAssertNil(uidQ?["acl_epoch"])
        XCTAssertFalse(uidRecovered.resyncRequired)
        XCTAssertNotNil(uidRecovered.stagedSyncJson)
        XCTAssertEqual(uidRecovered.storeUid, "uid-inst_a2")
        XCTAssertEqual(uidRecovered.revEpoch, "ep_new_1")
        XCTAssertEqual(uidRecovered.aclEpoch, 1)
        XCTAssertEqual(uidRecovered.viewerScope, "v_alice_3")
        XCTAssertEqual(try drainAll().map(\.headSeq), [5])

        // 6. Post-drain non-resync schemaVersion/revEpoch rotation resets fences; same-store resync never downgrades sinceSeq;
        //    post-drain non-resync store_uid rotation resets sinceSeq and clears stale schemaVersion/fences.
        let schemaBump = StagedDeltaRecord(
            instanceId: "inst_a", principalHash: phAlice, storeId: "default",
            storeUid: "uid-inst_a2", schemaVersion: 4,
            sinceSeq: 5, headSeq: 6, eventsFloorSeq: 0,
            badges: BackgroundBadges(unread: 0, mentions: 0, waiting: 0, decide: 0),
            tsMs: clock.now()
        )
        try cache.stageDelta(schemaBump, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), ownerPrincipalHash: phAlice, ownerDeviceId: "dev_a")
        let curAfterSchema = try cache.cursor(forPairingId: pairingA)
        XCTAssertEqual(curAfterSchema.sinceSeq, 6)
        XCTAssertEqual(curAfterSchema.schemaVersion, 4)
        XCTAssertNil(curAfterSchema.revEpoch)
        XCTAssertNil(curAfterSchema.aclEpoch)
        XCTAssertNil(curAfterSchema.viewerScope)
        _ = try drainAll()

        let sameStoreLowerResync = StagedDeltaRecord(
            instanceId: "inst_a", principalHash: phAlice, storeId: "default",
            storeUid: "uid-inst_a2", schemaVersion: 4,
            sinceSeq: 6, headSeq: 4, eventsFloorSeq: 0, resyncRequired: true,
            badges: BackgroundBadges(unread: 0, mentions: 0, waiting: 0, decide: 0),
            tsMs: clock.now()
        )
        try cache.stageDelta(sameStoreLowerResync, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), ownerPrincipalHash: phAlice, ownerDeviceId: "dev_a")
        XCTAssertEqual(try cache.cursor(forPairingId: pairingA).sinceSeq, 6)
        _ = try drainAll()

        let nonResyncUidRotate = StagedDeltaRecord(
            instanceId: "inst_a", principalHash: phAlice, storeId: "default",
            storeUid: "uid-inst_a3",
            sinceSeq: 0, headSeq: 2, eventsFloorSeq: 0,
            badges: BackgroundBadges(unread: 0, mentions: 0, waiting: 0, decide: 0),
            tsMs: clock.now()
        )
        try cache.stageDelta(nonResyncUidRotate, forPairingId: pairingA, etag: nil, etagKey: nil, nowMs: clock.now(), ownerPrincipalHash: phAlice, ownerDeviceId: "dev_a")
        let curAfterUid3 = try cache.cursor(forPairingId: pairingA)
        XCTAssertEqual(curAfterUid3.storeUid, "uid-inst_a3")
        XCTAssertEqual(curAfterUid3.sinceSeq, 2)
        XCTAssertNil(curAfterUid3.schemaVersion)
        XCTAssertNil(curAfterUid3.revEpoch)
        XCTAssertNil(curAfterUid3.aclEpoch)
        XCTAssertNil(curAfterUid3.viewerScope)
    }

    func testBackgroundOutboxProbe68KiBCapWipeGenerationSafetyBadgeFenceAndRelayExactMatch() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let phAlice = PrincipalHash.compute("human:alice")
        try credStore.save(makeCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            serverURL: serverA,
            deviceId: "dev_a",
            principal: "human:alice",
            accessToken: "acc_old",
            refreshToken: "ref_old",
            nowMs: clock.now()
        ))

        // 1. probeOp 68 KiB (69,632 B) boundary vs 64 KiB (65,536 B) upload response cap.
        let expectedProbeCap = 64 * 1024 + 4 * 1024
        XCTAssertEqual(expectedProbeCap, 69_632)

        func makeExactSizeJSON(prefix: String, suffix: String, totalBytes: Int) -> Data {
            let padCount = totalBytes - prefix.utf8.count - suffix.utf8.count
            XCTAssertGreaterThanOrEqual(padCount, 0)
            let raw = prefix + String(repeating: "a", count: padCount) + suffix
            let data = Data(raw.utf8)
            XCTAssertEqual(data.count, totalBytes)
            return data
        }

        // 64 KiB outcome JSON object plus ~300 B outer handle_get_op_status envelope.
        let outcome64KiB = makeExactSizeJSON(prefix: "{\"blob\":\"", suffix: "\"}", totalBytes: 64 * 1024)
        let outcome64KiBStr = try XCTUnwrap(String(data: outcome64KiB, encoding: .utf8))
        let v1Envelope64KiB = Data((
            "{\"ok\":true,\"store_id\":\"default\",\"boot_id\":\"boot-1234567890abcdef\","
            + "\"client_op_id\":\"op-probe-64k-env\",\"status\":\"committed\","
            + "\"created_at\":1798000000000,\"updated_at\":1798000001000,\"seq\":101,"
            + "\"error\":null,\"outcome\":" + outcome64KiBStr + "}"
        ).utf8)
        XCTAssertGreaterThan(v1Envelope64KiB.count, 64 * 1024)
        XCTAssertLessThan(v1Envelope64KiB.count, expectedProbeCap)

        let v2Envelope64KiB = Data((
            "{\"ok\":true,\"record\":{\"store_id\":\"default\",\"boot_id\":\"boot-1234567890abcdef\","
            + "\"client_op_id\":\"op-probe-v2-64k\",\"status\":\"committed\","
            + "\"created_at\":1798000000000,\"updated_at\":1798000001000,\"result_seq\":102,"
            + "\"error\":null,\"outcome\":" + outcome64KiBStr + "}}"
        ).utf8)
        XCTAssertGreaterThan(v2Envelope64KiB.count, 64 * 1024)
        XCTAssertLessThan(v2Envelope64KiB.count, expectedProbeCap)

        let exact68KiB = makeExactSizeJSON(
            prefix: "{\"ok\":true,\"status\":\"committed\",\"seq\":103,\"outcome\":\"",
            suffix: "\"}",
            totalBytes: expectedProbeCap
        )
        let over68KiB = makeExactSizeJSON(
            prefix: "{\"ok\":true,\"status\":\"committed\",\"seq\":104,\"outcome\":\"",
            suffix: "\"}",
            totalBytes: expectedProbeCap + 1
        )
        let tier1LeakProbe = Data(
            "{\"ok\":true,\"status\":\"committed\",\"seq\":105,\"outcome\":{\"access_token\":\"leak\"}}".utf8
        )

        let transport = BGTestHTTPTransport { req in
            switch req.url.path {
            case "/api/ops/op-probe-64k-env":
                return HTTPResponse(statusCode: 200, body: v1Envelope64KiB)
            case "/api/v1/ops/op-probe-v2-64k":
                return HTTPResponse(statusCode: 200, body: v2Envelope64KiB)
            case "/api/ops/op-probe-exact-68k":
                return HTTPResponse(statusCode: 200, body: exact68KiB)
            case "/api/ops/op-probe-over-68k":
                return HTTPResponse(statusCode: 200, body: over68KiB)
            case "/api/ops/op-probe-tier1":
                return HTTPResponse(statusCode: 200, body: tier1LeakProbe)
            default:
                return HTTPResponse(statusCode: 404)
            }
        }
        let exact64KiBUpload = makeExactSizeJSON(
            prefix: "{\"ok\":true,\"head_seq\":201,\"pad\":\"",
            suffix: "\"}",
            totalBytes: 64 * 1024
        )
        let over64KiBUpload = makeExactSizeJSON(
            prefix: "{\"ok\":true,\"head_seq\":202,\"pad\":\"",
            suffix: "\"}",
            totalBytes: 64 * 1024 + 1
        )
        let dispatcher = BGTestUploadDispatcher { req, _ in
            if req.clientOpId == "op-upload-64k" {
                return .completed(HTTPResponse(statusCode: 200, body: exact64KiBUpload))
            }
            if req.clientOpId == "op-upload-over-64k" {
                return .completed(HTTPResponse(statusCode: 200, body: over64KiBUpload))
            }
            return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":1}".utf8)))
        }
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: transport),
            nowMs: { clock.now() }
        )
        let outbox = BackgroundOutboxEngine(
            cache: cache,
            transport: transport,
            uploadDispatcher: dispatcher,
            tokenProvider: tokens,
            nowMs: { clock.now() }
        )

        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-probe-64k-env", storeId: "default", door: .oneWay, kind: "commit", createdAtMs: clock.now(), payload: .hint),
            try BackgroundOutboxHandoff(clientOpId: "op-probe-exact-68k", storeId: "default", door: .oneWay, kind: "commit", createdAtMs: clock.now() + 1, payload: .hint),
            try BackgroundOutboxHandoff(clientOpId: "op-probe-over-68k", storeId: "default", door: .oneWay, kind: "commit", createdAtMs: clock.now() + 2, payload: .hint),
        ], instanceId: "inst_a", principalHash: phAlice)

        let v1Receipts = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(v1Receipts.map(\.clientOpId), ["op-probe-64k-env", "op-probe-exact-68k"])
        XCTAssertEqual(v1Receipts.map(\.seq), [101, 103])
        let pendingAfterOver68k = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingAfterOver68k, 1, "69,633 B probe response must abortFlush and stay pending")
        for req in transport.requests() where req.url.path.hasPrefix("/api/ops/") {
            XCTAssertEqual(req.maxResponseBytes, expectedProbeCap)
        }

        await outbox.wipe(pairingId: pairingA)
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-probe-v2-64k", storeId: "default", door: .oneWay, kind: "commit", createdAtMs: clock.now() + 3, payload: .hint),
        ], instanceId: "inst_a", principalHash: phAlice)
        let v2Receipts = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a", apiPrefix: "/api/v1")
        XCTAssertEqual(v2Receipts.map(\.clientOpId), ["op-probe-v2-64k"])
        XCTAssertEqual(v2Receipts.map(\.seq), [102])
        let v2Req = try XCTUnwrap(transport.requests().last)
        XCTAssertEqual(v2Req.url.path, "/api/v1/ops/op-probe-v2-64k")
        XCTAssertEqual(v2Req.maxResponseBytes, expectedProbeCap)

        // rejectTier1Keys: true still fails closed on probeOp.
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-probe-tier1", storeId: "default", door: .oneWay, kind: "commit", createdAtMs: clock.now() + 4, payload: .hint),
        ], instanceId: "inst_a", principalHash: phAlice)
        let tier1Receipts = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(tier1Receipts.isEmpty)
        let pendingAfterTier1 = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingAfterTier1, 1)

        // classifyUploadResponse remains capped at 64 KiB (65,536 B).
        await outbox.wipe(pairingId: pairingA)
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-upload-64k", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 5, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-upload-over-64k", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 6, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        let uploadReceipts = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(uploadReceipts.map(\.clientOpId), ["op-upload-64k"])
        XCTAssertEqual(uploadReceipts.map(\.seq), [201])
        let pendingOver64kUpload = await outbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingOver64kUpload, 1)
        let deferredOver64k = await outbox.recordBackgroundUploadCompletion(
            pairingId: pairingA,
            clientOpId: "op-upload-over-64k",
            response: HTTPResponse(statusCode: 200, body: over64KiBUpload),
            errorDescription: nil
        )
        XCTAssertNil(deferredOver64k)

        // 2. Wipe generation safety:
        // (a) A handoff arriving while wipe awaits cancelAll must not have its new outbox/ deleted.
        await outbox.wipe(pairingId: pairingA)
        final class HookedCancelDispatcher: BackgroundUploadDispatching, @unchecked Sendable {
            private let lock = NSLock()
            private var onCancel: (@Sendable () async -> Void)?
            private var onUpload: (@Sendable (BackgroundUploadRequest) async -> BackgroundUploadResult)?

            func setOnCancel(_ hook: (@Sendable () async -> Void)?) {
                lock.withLock { onCancel = hook }
            }

            func setOnUpload(_ hook: (@Sendable (BackgroundUploadRequest) async -> BackgroundUploadResult)?) {
                lock.withLock { onUpload = hook }
            }

            func enqueueUpload(_ request: BackgroundUploadRequest) async throws -> BackgroundUploadResult {
                let hook = lock.withLock { onUpload }
                if let hook { return await hook(request) }
                return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":301}".utf8)))
            }

            func cancelAll(pairingId _: String, sessionIdentifier _: String, reattachIfNeeded _: Bool) async {
                let hook = lock.withLock { onCancel }
                if let hook { await hook() }
            }
        }

        let hookedDispatcher = HookedCancelDispatcher()
        let hookedTransport = BGTestHTTPTransport { req in
            if req.url.path == "/api/auth/token" {
                let body = try JSONValue.object([
                    "device_id": .string("dev_a"),
                    "instance_id": .string("inst_a"),
                    "principal": .string("human:alice"),
                    "scopes": .array([.string("owner")]),
                    "access_token": .string("acc_new"),
                    "access_expires_in": .int(900),
                    "refresh_token": .string("ref_new"),
                    "refresh_expires_in": .int(86_400),
                ]).encodeData()
                return HTTPResponse(statusCode: 200, body: body)
            }
            return HTTPResponse(statusCode: 200, body: Data("{\"status\":\"committed\",\"seq\":300}".utf8))
        }
        let hookedTokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: hookedTransport),
            nowMs: { clock.now() }
        )
        let genOutbox = BackgroundOutboxEngine(
            cache: cache,
            transport: hookedTransport,
            uploadDispatcher: hookedDispatcher,
            tokenProvider: hookedTokens,
            nowMs: { clock.now() }
        )

        _ = try await genOutbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-old-gen", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now(), payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        let newGenItem = try BackgroundOutboxHandoff(
            clientOpId: "op-new-gen",
            storeId: "default",
            door: .twoWay,
            kind: "commit",
            createdAtMs: clock.now() + 1,
            payload: .commit(preconditions: [], ops: [])
        )
        let targetPairing = pairingA
        hookedDispatcher.setOnCancel {
            _ = try? await genOutbox.handoff(
                pairingId: targetPairing,
                items: [newGenItem],
                instanceId: "inst_a",
                principalHash: phAlice
            )
        }
        await genOutbox.wipe(pairingId: pairingA)
        hookedDispatcher.setOnCancel(nil)

        let pendingAfterConcurrentWipe = await genOutbox.pendingCount(pairingId: pairingA)
        XCTAssertEqual(pendingAfterConcurrentWipe, 1, "wipe must not delete a newer generation's outbox directory")
        let newGenPayloads = try FileManager.default.contentsOfDirectory(
            atPath: cache.outboxDirectory(for: pairingA).appendingPathComponent("payloads", isDirectory: true).path
        )
        XCTAssertEqual(newGenPayloads.count, 1)
        let flushedNewGen = await genOutbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(flushedNewGen.map(\.clientOpId), ["op-new-gen"])

        // (b) Wipe during a 401 token refresh inside flush must abort before probing /api/ops.
        final class WipeOnRefreshProvider: BearerTokenProviding, @unchecked Sendable {
            private let base: BearerTokenProviding
            private let onForceRefresh: @Sendable () async -> Void

            init(base: BearerTokenProviding, onForceRefresh: @escaping @Sendable () async -> Void) {
                self.base = base
                self.onForceRefresh = onForceRefresh
            }

            func validCredentials(
                pairingId: String,
                serverURL: NormalizedServerURL,
                expectedInstanceId: String,
                forceRefresh: Bool
            ) async throws -> PairingCredentials {
                let creds = try await base.validCredentials(
                    pairingId: pairingId,
                    serverURL: serverURL,
                    expectedInstanceId: expectedInstanceId,
                    forceRefresh: forceRefresh
                )
                if forceRefresh {
                    await onForceRefresh()
                }
                return creds
            }

            func cancel(pairingId: String) async {
                await base.cancel(pairingId: pairingId)
            }
        }

        let wipeDuringRefreshTransport = BGTestHTTPTransport { req in
            if req.url.path == "/api/auth/token" {
                let body = try JSONValue.object([
                    "device_id": .string("dev_a"),
                    "instance_id": .string("inst_a"),
                    "principal": .string("human:alice"),
                    "scopes": .array([.string("owner")]),
                    "access_token": .string("acc_after_wipe"),
                    "access_expires_in": .int(900),
                    "refresh_token": .string("ref_after_wipe"),
                    "refresh_expires_in": .int(86_400),
                ]).encodeData()
                return HTTPResponse(statusCode: 200, body: body)
            }
            return HTTPResponse(statusCode: 200, body: Data("{\"status\":\"committed\",\"seq\":302}".utf8))
        }
        let baseRefreshTokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: wipeDuringRefreshTransport),
            nowMs: { clock.now() }
        )
        let boxOutbox = BGEventBox<BackgroundOutboxEngine>()
        let wipingTokens = WipeOnRefreshProvider(base: baseRefreshTokens) {
            if let engine = boxOutbox.snapshot().first {
                await engine.wipe(pairingId: targetPairing)
            }
        }
        let refreshDispatcher = BGTestUploadDispatcher { _, _ in
            .completed(HTTPResponse(statusCode: 401))
        }
        let refreshOutbox = BackgroundOutboxEngine(
            cache: cache,
            transport: wipeDuringRefreshTransport,
            uploadDispatcher: refreshDispatcher,
            tokenProvider: wipingTokens,
            nowMs: { clock.now() }
        )
        boxOutbox.append(refreshOutbox)
        _ = try await refreshOutbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-401-wiped", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 2, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        let afterWipeReceipts = await refreshOutbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(afterWipeReceipts.isEmpty)
        XCTAssertFalse(
            wipeDuringRefreshTransport.requests().contains(where: { $0.url.path.hasPrefix("/api/ops/") }),
            "flush must not probe /api/ops after wipe ran during 401 token refresh"
        )

        // 3. Profile-fenced setBadge allows push-disabled live pairings and ignores stale/missing profiles.
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Home",
            principalHash: phAlice,
            deviceId: "dev_a",
            pushEnabled: false,
            updatedAtMs: clock.now()
        ))
        XCTAssertEqual(try cache.profile(forPairingId: pairingA)?.instanceId, "inst_a")
        XCTAssertEqual(
            try cache.setBadge(forPairingId: pairingA, badgeCount: 4, unreadCount: 4, nowMs: clock.now(), requireProfileInstanceId: "inst_a"),
            4
        )
        XCTAssertEqual(try cache.badgeSnapshot()[pairingA]?.badgeCount, 4)
        XCTAssertEqual(
            try cache.setBadge(forPairingId: pairingA, badgeCount: 99, unreadCount: 99, nowMs: clock.now() + 1, requireProfileInstanceId: "inst_stale"),
            4
        )
        XCTAssertEqual(try cache.badgeSnapshot()[pairingA]?.badgeCount, 4)

        // 4. PushRelayURL.resolveConfigured exact-matches $(IMP_PUSH_RELAY_URL) only; other $(...) fail closed.
        XCTAssertEqual(PushRelayURL.resolveConfigured(nil), ImpromptuConstants.defaultPushRelayURL)
        XCTAssertEqual(PushRelayURL.resolveConfigured(""), ImpromptuConstants.defaultPushRelayURL)
        XCTAssertEqual(PushRelayURL.resolveConfigured("   "), ImpromptuConstants.defaultPushRelayURL)
        XCTAssertEqual(PushRelayURL.resolveConfigured("$(IMP_PUSH_RELAY_URL)"), ImpromptuConstants.defaultPushRelayURL)
        XCTAssertEqual(PushRelayURL.resolveConfigured("  $(IMP_PUSH_RELAY_URL)\n"), ImpromptuConstants.defaultPushRelayURL)
        for badVar in ["$(OTHER_RELAY)", "$(IMP_PUSH_RELAY_URL)/extra", "$()"] {
            let resolved = PushRelayURL.resolveConfigured(badVar)
            XCTAssertEqual(resolved, badVar, "resolveConfigured must pass \(badVar) through verbatim")
            XCTAssertThrowsError(try PushRelayURL.normalize(resolved)) { err in
                guard case PushCryptoError.invalidRelayURL = err else {
                    return XCTFail("expected invalidRelayURL for \(badVar), got \(err)")
                }
            }
        }
    }

    func testMultiUserNotificationDeepLinkStrictApnsEnvelopeAndPushRouting() async throws {
        // 1. NotificationDeepLink round-trips optional store and rejects unknown keys or invalid store.
        let scopedRoute = try InstanceRoute.fromJSONValue(.object([
            "store": .string("team-core"),
            "view": .string("chat"),
            "channel": .string("eng"),
            "thread": .string("msg-77"),
        ]))
        let scopedLink = try NotificationDeepLink(pairingId: pairingA.uppercased(), route: scopedRoute)
        XCTAssertEqual(scopedLink.toUserInfo(), [
            "pairing_id": pairingA,
            "store": "team-core",
            "view": "chat",
            "channel": "eng",
            "thread": "msg-77",
        ])
        let parsedScoped = NotificationDeepLink.parse(userInfo: [
            NotificationDeepLink.userInfoKey: [
                "pairing_id": pairingA,
                "store": "team-core",
                "view": "chat",
                "channel": "eng",
                "thread": "msg-77",
            ],
        ])
        XCTAssertEqual(parsedScoped?.toUserInfo()["store"], "team-core")
        XCTAssertEqual(parsedScoped?.pairingId, pairingA)

        let plainLink = try NotificationDeepLink(pairingId: pairingA, route: try InstanceRoute(view: "chat"))
        XCTAssertNil(plainLink.toUserInfo()["store"])

        let nullStoreParsed = NotificationDeepLink.parse(userInfo: [
            NotificationDeepLink.userInfoKey: [
                "pairing_id": pairingA,
                "store": NSNull(),
                "view": "chat",
            ] as [AnyHashable: Any],
        ])
        XCTAssertNotNil(nullStoreParsed)
        XCTAssertNil(nullStoreParsed?.toUserInfo()["store"])

        for unknownKey in ["url", "store_id", "host"] {
            XCTAssertNil(NotificationDeepLink.parse(userInfo: [
                NotificationDeepLink.userInfoKey: [
                    "pairing_id": pairingA,
                    "view": "chat",
                    unknownKey: "team-core",
                ],
            ]), "expected unknown key \(unknownKey) to be rejected")
        }
        XCTAssertNil(NotificationDeepLink.parse(userInfo: [
            NotificationDeepLink.userInfoKey: [
                "pairing_id": pairingA,
                "view": "chat",
                1: "team-core",
            ] as [AnyHashable: Any],
        ]))
        for badStore: Any in [
            "",
            "   ",
            " team-core ",
            "all",
            "../x",
            "Team-Core",
            ".a",
            "a/b",
            "a:b",
            "café",
            "a" + String(repeating: "b", count: 64),
            123,
            true,
        ] {
            XCTAssertNil(NotificationDeepLink.parse(userInfo: [
                NotificationDeepLink.userInfoKey: [
                    "pairing_id": pairingA,
                    "view": "chat",
                    "store": badStore,
                ] as [AnyHashable: Any],
            ]), "expected invalid store \(badStore) to be rejected")
        }

        // 2. ApnsImpEnvelope.parse enforces exact string-key allowlists on e2ee, wake, and silent.
        let baseE2EE: [AnyHashable: Any] = [
            "v": 1, "mode": "e2ee", "rid": "rt_a", "mid": "m1", "enc": "AA", "ct": "BB",
        ]
        let baseWake: [AnyHashable: Any] = [
            "v": 1, "mode": "wake", "rid": "rt_a", "mid": "m1",
        ]
        let baseSilent: [AnyHashable: Any] = [
            "v": 1, "mode": "silent", "rid": "rt_a", "mid": "m1",
        ]
        XCTAssertEqual(ApnsImpEnvelope.parse(userInfo: ["imp": baseE2EE])?.mode, .e2ee)
        XCTAssertEqual(ApnsImpEnvelope.parse(userInfo: ["imp": baseWake])?.mode, .wake)
        XCTAssertEqual(ApnsImpEnvelope.parse(userInfo: ["imp": baseSilent])?.mode, .silent)

        let extraKeys = ["store", "store_id", "store_uid", "route", "view", "channel", "thread", "target", "extra"]
        for (label, base) in [("e2ee", baseE2EE), ("wake", baseWake), ("silent", baseSilent)] {
            for extra in extraKeys {
                var leaky = base
                leaky[extra] = "team-core"
                XCTAssertNil(
                    ApnsImpEnvelope.parse(userInfo: ["imp": leaky]),
                    "expected \(label) envelope with extra key \(extra) to be rejected"
                )
            }
            var leakyNull = base
            leakyNull["store"] = NSNull()
            XCTAssertNil(
                ApnsImpEnvelope.parse(userInfo: ["imp": leakyNull]),
                "expected \(label) envelope with null store key to be rejected"
            )
            var nonStringKey = base
            nonStringKey[1] = "x"
            XCTAssertNil(
                ApnsImpEnvelope.parse(userInfo: ["imp": nonStringKey]),
                "expected \(label) envelope with non-string key to be rejected"
            )
        }
        for (label, base) in [("wake", baseWake), ("silent", baseSilent)] {
            for forbidden in ["enc", "ct"] {
                var bad = base
                bad[forbidden] = "AA"
                XCTAssertNil(ApnsImpEnvelope.parse(userInfo: ["imp": bad]), "\(label) must reject \(forbidden)")
            }
            var sixKeyCipher = base
            sixKeyCipher["enc"] = "AA"
            sixKeyCipher["ct"] = "BB"
            XCTAssertNil(ApnsImpEnvelope.parse(userInfo: ["imp": sixKeyCipher]), "\(label) must reject enc+ct")
            var sixKeyExtra = base
            sixKeyExtra["store"] = "team-core"
            sixKeyExtra["route"] = "chat"
            XCTAssertNil(ApnsImpEnvelope.parse(userInfo: ["imp": sixKeyExtra]), "\(label) must reject 2 extra keys")
            var sixKeyNonString = base
            sixKeyNonString[1] = "x"
            sixKeyNonString[2] = "y"
            XCTAssertNil(ApnsImpEnvelope.parse(userInfo: ["imp": sixKeyNonString]), "\(label) must reject 2 non-string keys")
        }
        var fourKeyE2EE = baseE2EE
        fourKeyE2EE.removeValue(forKey: "enc")
        fourKeyE2EE.removeValue(forKey: "ct")
        XCTAssertNil(ApnsImpEnvelope.parse(userInfo: ["imp": fourKeyE2EE]))

        // 3. StagedDeltaRecord.summaryPreview() space resolution and fail-closed fallback.
        let ph = PrincipalHash.compute("human:alice")
        let badges = BackgroundBadges(unread: 1, mentions: 0, waiting: 0, decide: 0)
        func makeRecord(
            storeId: String,
            messages: [JSONValue] = [],
            inbox: [JSONValue] = [],
            brief: [JSONValue] = []
        ) -> StagedDeltaRecord {
            StagedDeltaRecord(
                instanceId: "inst_a",
                principalHash: ph,
                storeId: storeId,
                sinceSeq: 0,
                headSeq: 1,
                eventsFloorSeq: 0,
                badges: badges,
                messages: messages,
                inbox: inbox,
                brief: brief,
                tsMs: 1_798_000_000_000
            )
        }

        XCTAssertEqual(
            makeRecord(storeId: "default", messages: [.object([
                "body": .string("hi"), "channel": .string("main"), "thread_id": .string("t1"),
            ])]).summaryPreview()?.route.toJSONValue(),
            .object(["view": .string("chat"), "channel": .string("main"), "thread": .string("t1")])
        )
        XCTAssertEqual(
            makeRecord(storeId: "team-core", inbox: [.object([
                "title": .string("Approve"), "channel": .string("ops"), "store_id": .null, "store": .null,
            ])]).summaryPreview()?.route.toJSONValue(),
            .object(["store": .string("team-core"), "view": .string("needs_you"), "channel": .string("ops")])
        )
        XCTAssertEqual(
            makeRecord(storeId: "team-core", messages: [.object([
                "body": .string("hi"), "channel": .string("eng"), "thread_id": .string("t2"),
                "store_id": .string("team-alpha"), "store": .string("team-beta"),
            ])]).summaryPreview()?.route.toJSONValue(),
            .object(["store": .string("team-alpha"), "view": .string("chat"), "channel": .string("eng"), "thread": .string("t2")])
        )
        XCTAssertEqual(
            makeRecord(storeId: "default", brief: [.object([
                "title": .string("Ship"), "summary": .string("Done"), "channel": .string("ops"), "id": .string("b1"),
                "store_id": .null, "store": .string("team-beta"),
            ])]).summaryPreview()?.route.toJSONValue(),
            .object(["store": .string("team-beta"), "view": .string("tasks"), "channel": .string("ops"), "thread": .string("b1")])
        )
        XCTAssertEqual(
            makeRecord(storeId: "team-core", messages: [.object([
                "body": .string("hi"), "channel": .string("main"), "thread_id": .string("t3"),
                "store_id": .string("default"),
            ])]).summaryPreview()?.route.toJSONValue(),
            .object(["view": .string("chat"), "channel": .string("main"), "thread": .string("t3")])
        )
        for badVal: JSONValue in [.string("all"), .string("../x"), .string(""), .string("   "), .string("Team-Core"), .int(7)] {
            XCTAssertEqual(
                makeRecord(storeId: "team-core", inbox: [.object([
                    "title": .string("Approve"), "channel": .string("ops"), "store_id": badVal, "store": .string("team-beta"),
                ])]).summaryPreview()?.route,
                try InstanceRoute(view: "needs_you")
            )
            XCTAssertEqual(
                makeRecord(storeId: "team-core", messages: [.object([
                    "body": .string("hi"), "channel": .string("eng"), "thread_id": .string("t4"), "store": badVal,
                ])]).summaryPreview()?.route,
                try InstanceRoute(view: "chat")
            )
            XCTAssertEqual(
                makeRecord(storeId: "team-core", brief: [.object([
                    "title": .string("Ship"), "channel": .string("ops"), "id": .string("b2"), "store_id": badVal,
                ])]).summaryPreview()?.route,
                try InstanceRoute(view: "tasks")
            )
        }
        XCTAssertEqual(
            makeRecord(storeId: "Team-Core", messages: [.object([
                "body": .string("hi"), "channel": .string("eng"), "thread_id": .string("t5"),
            ])]).summaryPreview()?.route,
            try InstanceRoute(view: "chat")
        )

        // 4. HPKE e2ee and wake routing + space-scoped threadIdentifier.
        #if canImport(CryptoKit)
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let pushStore = InMemoryPushCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", nowMs: clock.now()))

        let keyPair = try PushCrypto.generateKeyPair()
        let senderTagB64 = Base64URL.encode(try PushCrypto.generateSenderTag())
        var pushCreds = PairingPushCredentials(
            pairingId: pairingA,
            instanceId: "inst_a",
            deviceId: "dev_a",
            relayURL: relayURL,
            mode: .e2ee,
            privateKeyB64URL: Base64URL.encode(keyPair.privateKey),
            publicKeyB64URL: Base64URL.encode(keyPair.publicKey),
            senderTagB64URL: senderTagB64,
            route: RelayRouteCredential(
                relayToken: "k1.tok_a",
                routeId: "rt_a",
                revokeSecret: "rev_a",
                expiresAtMs: clock.now() + 86_400_000,
                pushTokenHex: apnsTokenA,
                env: .prod
            ),
            updatedAtMs: clock.now()
        )
        try pushStore.save(pushCreds)
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Team Hub",
            principalHash: ph,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .e2ee,
            pushEnabled: true,
            storeId: "default",
            updatedAtMs: clock.now()
        ))

        let transport = BGTestHTTPTransport { _ in
            throw HTTPTransportError.offline("offline")
        }
        let api = ImpromptuAPIClient(transport: transport)
        let tokens = CredentialStoreBearerProvider(credentialStore: credStore, apiClient: api, nowMs: { clock.now() })
        let fetcher = BackgroundDeltaFetcher(transport: transport, tokenProvider: tokens, cache: cache, nowMs: { clock.now() })
        let processor = NotificationServiceProcessor(pushStore: pushStore, cache: cache, deltaFetcher: fetcher, nowMs: { clock.now() })
        let env = NetworkEnvironment(isSatisfied: true)

        func sealE2EE(route: [String: JSONValue], msgId: String, extraOuterKey: String? = nil) throws -> [AnyHashable: Any] {
            let pt = try JSONValue.object([
                "v": .int(1),
                "sender_tag": .string(senderTagB64),
                "kind": .string("mention"),
                "title": .string("Ping"),
                "body": .string("Check this"),
                "route": .object(route),
                "seq": .int(10),
                "badge": .int(1),
                "ts_ms": .int(clock.now()),
            ]).encodeData()
            let aad = PushCrypto.buildAAD(routeId: "rt_a", instanceId: "inst_a", msgId: msgId)
            let sealed = try PushCrypto.sealBase(publicKey: keyPair.publicKey, info: PushCrypto.pushInfo, aad: aad, plaintext: pt)
            var imp: [AnyHashable: Any] = [
                "v": 1,
                "mode": "e2ee",
                "rid": "rt_a",
                "mid": msgId,
                "enc": Base64URL.encode(sealed.enc),
                "ct": Base64URL.encode(sealed.ct),
            ]
            if let extraOuterKey { imp[extraOuterKey] = "team-core" }
            return ["aps": ["mutable-content": 1], "imp": imp]
        }

        let e2eeThread = await processor.process(
            userInfo: try sealE2EE(route: ["store": .string("team-core"), "view": .string("chat"), "thread": .string("msg-77")], msgId: "m-1"),
            environment: env
        )
        XCTAssertEqual(e2eeThread.outcome, .decryptedE2EE)
        XCTAssertEqual(e2eeThread.deepLink?.route.store, "team-core")
        XCTAssertEqual(e2eeThread.threadIdentifier, "\(pairingA):team-core:msg-77")

        let e2eeNoThread = await processor.process(
            userInfo: try sealE2EE(route: ["store": .string("team-core"), "view": .string("needs_you")], msgId: "m-2"),
            environment: env
        )
        XCTAssertEqual(e2eeNoThread.outcome, .decryptedE2EE)
        XCTAssertEqual(e2eeNoThread.deepLink?.route.store, "team-core")
        XCTAssertEqual(e2eeNoThread.threadIdentifier, "\(pairingA):team-core")

        let e2eeDefaultThread = await processor.process(
            userInfo: try sealE2EE(route: ["store": .string("default"), "view": .string("chat"), "thread": .string("msg-77")], msgId: "m-3"),
            environment: env
        )
        XCTAssertEqual(e2eeDefaultThread.threadIdentifier, "\(pairingA):msg-77")

        let e2eeDefaultNoThread = await processor.process(
            userInfo: try sealE2EE(route: ["store": .string("default"), "view": .string("chat")], msgId: "m-4"),
            environment: env
        )
        XCTAssertEqual(e2eeDefaultNoThread.threadIdentifier, pairingA)

        let e2eeNilThread = await processor.process(
            userInfo: try sealE2EE(route: ["view": .string("chat"), "thread": .string("msg-77")], msgId: "m-5"),
            environment: env
        )
        XCTAssertEqual(e2eeNilThread.threadIdentifier, "\(pairingA):msg-77")

        let e2eeNilNoThread = await processor.process(
            userInfo: try sealE2EE(route: ["view": .string("chat")], msgId: "m-6"),
            environment: env
        )
        XCTAssertEqual(e2eeNilNoThread.threadIdentifier, pairingA)

        for (idx, badStore) in ([.string("all"), .string("../x"), .string(""), .string("Team-Core"), .int(42)] as [JSONValue]).enumerated() {
            let res = await processor.process(
                userInfo: try sealE2EE(route: ["store": badStore, "view": .string("chat")], msgId: "m-bad-\(idx)"),
                environment: env
            )
            XCTAssertEqual(res.outcome, .fallbackInvalidPayload)
            XCTAssertEqual(res.title, "Impromptu")
            XCTAssertEqual(res.body, "New activity")
            XCTAssertNil(res.deepLink)
        }

        let leakyE2EE = await processor.process(
            userInfo: try sealE2EE(route: ["store": .string("team-core"), "view": .string("chat")], msgId: "m-leak", extraOuterKey: "store"),
            environment: env
        )
        XCTAssertEqual(leakyE2EE.outcome, .fallbackInvalidEnvelope)
        XCTAssertNil(leakyE2EE.deepLink)

        // Wake mode: item store_id (inbox, no thread) and profile storeId (message, with thread).
        pushCreds.mode = .wake
        try pushStore.save(pushCreds)
        let leakyWake = await processor.process(
            userInfo: ["imp": ["v": 1, "mode": "wake", "rid": "rt_a", "mid": "w-leak", "store_id": "team-core"]],
            environment: env
        )
        XCTAssertEqual(leakyWake.outcome, .fallbackInvalidEnvelope)

        let inboxDelta = try JSONValue.object([
            "v": .int(1),
            "instance_id": .string("inst_a"),
            "store_id": .string("default"),
            "store_uid": .string("uid-default"),
            "since_seq": .int(0),
            "head_seq": .int(55),
            "events_floor_seq": .int(0),
            "badges": .object(["unread": .int(1), "mentions": .int(0), "waiting": .int(1), "decide": .int(0)]),
            "messages": .array([]),
            "threads": .array([]),
            "inbox": .array([.object(["title": .string("Review plan"), "channel": .string("ops"), "store_id": .string("team-core")])]),
            "brief": .array([]),
        ]).encodeData()
        transport.setHandler { _ in HTTPResponse(statusCode: 200, body: inboxDelta) }
        clock.advance(ms: 10_000)
        let wakeInbox = await processor.process(
            userInfo: ["imp": ["v": 1, "mode": "wake", "rid": "rt_a", "mid": "w-1"]],
            environment: env
        )
        XCTAssertEqual(wakeInbox.outcome, .wakeFetched)
        XCTAssertEqual(wakeInbox.deepLink?.route.toJSONValue().objectValue?["store"], .string("team-core"))
        XCTAssertEqual(wakeInbox.threadIdentifier, "\(pairingA):team-core")

        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: "inst_a",
            baseURL: serverA.baseURLString,
            localLabel: "Team Hub",
            principalHash: ph,
            deviceId: "dev_a",
            routeId: "rt_a",
            pushMode: .wake,
            pushEnabled: true,
            storeId: "team-core",
            updatedAtMs: clock.now()
        ))
        let teamDelta = try makeDeltaJSON(
            instanceId: "inst_a",
            sinceSeq: 55,
            headSeq: 60,
            messageBody: "Shared update",
            storeId: "team-core",
            storeUid: "uid-team-core"
        )
        transport.setHandler { _ in HTTPResponse(statusCode: 200, body: teamDelta) }
        clock.advance(ms: 10_000)
        let wakeMsg = await processor.process(
            userInfo: ["imp": ["v": 1, "mode": "wake", "rid": "rt_a", "mid": "w-2"]],
            environment: env
        )
        XCTAssertEqual(wakeMsg.outcome, .wakeFetched)
        XCTAssertEqual(wakeMsg.deepLink?.route.toJSONValue().objectValue?["store"], .string("team-core"))
        XCTAssertEqual(wakeMsg.threadIdentifier, "\(pairingA):team-core:thr-60")
        #endif
    }

    func testMultiUserBridgeClearStagedDeltasAndDeepLinkJSShim() throws {
        func decodeClear(_ argsJSON: String) throws -> ImpHostRequest {
            let env = try BridgeEnvelope.parse(
                data: Data("{\"v\":1,\"id\":\"1\",\"op\":\"background.clearStagedDeltas\",\"args\":\(argsJSON)}".utf8)
            )
            return try ImpHostRequest.decode(env)
        }

        XCTAssertEqual(try decodeClear("{}"), .backgroundClearStagedDeltas(storeId: nil))
        XCTAssertEqual(try decodeClear("{\"storeId\":null}"), .backgroundClearStagedDeltas(storeId: nil))
        XCTAssertEqual(try decodeClear("{\"storeId\":\"team-core\"}"), .backgroundClearStagedDeltas(storeId: "team-core"))
        XCTAssertEqual(try decodeClear("{\"storeId\":\"default\"}"), .backgroundClearStagedDeltas(storeId: "default"))
        XCTAssertEqual(try decodeClear("{\"storeId\":\"s_1.2-3\"}"), .backgroundClearStagedDeltas(storeId: "s_1.2-3"))

        let tooLong = "a" + String(repeating: "b", count: 64)
        for badArgs in [
            "{\"storeId\":\"\"}",
            "{\"storeId\":\"   \"}",
            "{\"storeId\":\" team-core \"}",
            "{\"storeId\":\"all\"}",
            "{\"storeId\":\"../x\"}",
            "{\"storeId\":\"Team\"}",
            "{\"storeId\":\"\(tooLong)\"}",
            "{\"storeId\":\"café\"}",
            "{\"storeId\":123}",
            "{\"storeId\":true}",
            "{\"storeId\":[]}",
            "{\"storeId\":{}}",
        ] {
            XCTAssertThrowsError(try decodeClear(badArgs), "expected invalidArguments for \(badArgs)") { err in
                guard case BridgeError.invalidArguments = err else {
                    return XCTFail("expected invalidArguments for \(badArgs), got \(err)")
                }
            }
        }
        let demoEnv = try BridgeEnvelope.parse(
            data: Data("{\"v\":1,\"id\":\"2\",\"op\":\"background.clearStagedDeltas\",\"args\":{\"storeId\":\"team-core\"}}".utf8)
        )
        XCTAssertThrowsError(
            try ImpHostRequest.decode(demoEnv, capabilities: ImpromptuConstants.impHostDemoCapabilities, isDemoContext: true)
        )

        #if canImport(JavaScriptCore)
        let paired = try NormalizedServerURL.parse("https://a.example.com/imp")
        let script = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "ch",
            eventToken: "tok",
            initialInsets: .zero,
            enableOfflineBootGuard: false
        )

        func makeHarness() throws -> JSContext {
            let ctx = try XCTUnwrap(JSContext())
            _ = ctx.evaluateScript("""
            var __posted = [], __listeners = {}, __deepLinks = [], __pushed = [], __timers = [], __popCount = 0;
            function EventTarget() {}
            EventTarget.prototype.addEventListener = function(k, fn) {
              if (this === window) { (__listeners[k] = __listeners[k] || []).push(fn); }
            };
            EventTarget.prototype.removeEventListener = function() {};
            function Event(type) { this.type = type; }
            function PopStateEvent(type) { this.type = type; }
            function URLSearchParams() { this._pairs = []; }
            URLSearchParams.prototype.set = function(k, v) {
              for (var i = 0; i < this._pairs.length; i += 1) {
                if (this._pairs[i][0] === k) { this._pairs[i][1] = String(v); return; }
              }
              this._pairs.push([String(k), String(v)]);
            };
            URLSearchParams.prototype.toString = function() {
              return this._pairs.map(function(p) { return encodeURIComponent(p[0]) + '=' + encodeURIComponent(p[1]); }).join('&');
            };
            function setTimeout(fn) { __timers.push(fn); return __timers.length; }
            var document = { addEventListener: function() {}, readyState: 'complete' };
            var window = {
              location: { origin: 'https://a.example.com', pathname: '/imp/', search: '', hash: '', href: 'https://a.example.com/imp/' },
              history: {
                pushState: function(_s, _t, url) {
                  __pushed.push(url);
                  var q = url.indexOf('?');
                  window.location.search = q >= 0 ? url.slice(q) : '';
                }
              },
              addEventListener: function(k, fn) { (__listeners[k] = __listeners[k] || []).push(fn); },
              removeEventListener: function() {},
              dispatchEvent: function(ev) {
                if (ev && ev.type === 'popstate') __popCount += 1;
              },
              webkit: { messageHandlers: { impHost: { postMessage: function(msg) {
                __posted.push(msg);
                return Promise.resolve({ ok: true });
              } } } }
            };
            window.top = window;
            window.self = window;
            function __emitDeepLink(payload) {
              (__listeners['ch'] || []).forEach(function(fn) {
                fn({ detail: { token: 'tok', kind: 'deepLink', payload: payload } });
              });
            }
            function __flushTimers() {
              while (__timers.length > 0) { (__timers.shift())(); }
            }
            """)
            _ = ctx.evaluateScript(script)
            XCTAssertNil(ctx.exception, "Bootstrap JS threw: \(String(describing: ctx.exception))")
            return ctx
        }

        // clearStagedDeltas forwarding, deepLink validation, buffering, and pre-ready -> ready flush.
        let ctx = try makeHarness()
        _ = ctx.evaluateScript("""
        window.ImpHost.background.clearStagedDeltas();
        window.ImpHost.background.clearStagedDeltas(undefined);
        window.ImpHost.background.clearStagedDeltas(null);
        window.ImpHost.background.clearStagedDeltas('team-core');
        window.ImpHost.background.clearStagedDeltas('');
        window.ImpHost.background.clearStagedDeltas('all');
        window.ImpHost.background.clearStagedDeltas(42);
        __emitDeepLink({ view: 'chat', store: 'all' });
        __emitDeepLink({ view: 'chat', store: 'team-core', channel: 'eng', thread: 't1' });
        window.ImpHost.lifecycle.onDeepLink(function(r) { __deepLinks.push(r); });
        __emitDeepLink({ view: 'chat' });
        __emitDeepLink({ view: 'chat', store: null });
        __emitDeepLink({ view: 'needs_you', store: 'team-core', channel: 'main', thread: 'post-42' });
        ['', '   ', 'all', '../x', 'Team', 'café', 'a' + 'b'.repeat(64), 123, false, {}, []].forEach(function(bad) {
          __emitDeepLink({ view: 'chat', store: bad });
        });
        __emitDeepLink({ view: 'needs_you', store: 'team-core' });
        __emitDeepLink({ view: 'needs_you', store: '../x' });
        __emitDeepLink({ view: 'diff', store: 'all' });
        window.ImpHost.offline.reportShellState({ status: 'ready', uiVersion: '1.0.0' });
        """)
        _ = ctx.evaluateScript("__flushTimers();")
        XCTAssertNil(ctx.exception)
        XCTAssertEqual(
            ctx.evaluateScript("JSON.stringify(__posted.filter(function(m){return m.op==='background.clearStagedDeltas';}).map(function(m){return m.args;}))")?.toString(),
            "[{},{},{},{\"storeId\":\"team-core\"},{\"storeId\":\"\"},{\"storeId\":\"all\"},{\"storeId\":42}]"
        )
        XCTAssertEqual(ctx.evaluateScript("__deepLinks.length")?.toInt32(), 4)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[0].store")?.toString(), "team-core")
        XCTAssertEqual(ctx.evaluateScript("Object.isFrozen(__deepLinks[0])")?.toBool(), true)
        XCTAssertEqual(ctx.evaluateScript("'store' in __deepLinks[1]")?.toBool(), false)
        XCTAssertEqual(ctx.evaluateScript("'store' in __deepLinks[2]")?.toBool(), false)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[3].view + ':' + __deepLinks[3].store + ':' + __deepLinks[3].thread")?.toString(), "chat:team-core:post-42")
        XCTAssertEqual(
            ctx.evaluateScript("JSON.stringify(__pushed)")?.toString(),
            "[\"/imp/?store=team-core&view=tasks&tab=global&filter=needs_you\"]"
        )
        XCTAssertEqual(ctx.evaluateScript("__popCount")?.toInt32(), 1)

        // Post-ready needs_you without store does not retain flushed store; invalid store is dropped.
        _ = ctx.evaluateScript("""
        __emitDeepLink({ view: 'needs_you', store: 'all' });
        __emitDeepLink({ view: 'needs_you' });
        __emitDeepLink({ view: 'needs_you', store: 'team-other' });
        """)
        XCTAssertEqual(
            ctx.evaluateScript("JSON.stringify(__pushed)")?.toString(),
            "[\"/imp/?store=team-core&view=tasks&tab=global&filter=needs_you\",\"/imp/?view=tasks&tab=global&filter=needs_you\",\"/imp/?store=team-other&view=tasks&tab=global&filter=needs_you\"]"
        )

        // Cleared on reportShellState('failed').
        let failedCtx = try makeHarness()
        _ = failedCtx.evaluateScript("""
        __emitDeepLink({ view: 'needs_you', store: 'team-core' });
        window.ImpHost.offline.reportShellState({ status: 'failed', reason: 'boot_error' });
        window.ImpHost.offline.reportShellState({ status: 'ready', uiVersion: '1.0.0' });
        """)
        _ = failedCtx.evaluateScript("__flushTimers();")
        XCTAssertEqual(failedCtx.evaluateScript("__pushed.length")?.toInt32(), 0)

        // Cleared on later non-needs_you deep link.
        let supersededCtx = try makeHarness()
        _ = supersededCtx.evaluateScript("""
        __emitDeepLink({ view: 'needs_you', store: 'team-core' });
        __emitDeepLink({ view: 'diff' });
        window.ImpHost.offline.reportShellState({ status: 'ready', uiVersion: '1.0.0' });
        """)
        _ = supersededCtx.evaluateScript("__flushTimers();")
        XCTAssertEqual(supersededCtx.evaluateScript("__pushed.length")?.toInt32(), 0)

        // Overwritten when a later pre-ready needs_you omits store.
        let resetStoreCtx = try makeHarness()
        _ = resetStoreCtx.evaluateScript("""
        __emitDeepLink({ view: 'needs_you', store: 'team-core' });
        __emitDeepLink({ view: 'needs_you' });
        window.ImpHost.offline.reportShellState({ status: 'ready', uiVersion: '1.0.0' });
        """)
        _ = resetStoreCtx.evaluateScript("__flushTimers();")
        XCTAssertEqual(
            resetStoreCtx.evaluateScript("JSON.stringify(__pushed)")?.toString(),
            "[\"/imp/?view=tasks&tab=global&filter=needs_you\"]"
        )
        #endif
    }

    func testSingleSpaceClearStagedDeltasIsolationCursorAndInFlightFence() throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let phAlice = PrincipalHash.compute("human:alice")
        let phBob = PrincipalHash.compute("human:bob")
        let badges = BackgroundBadges(unread: 1, mentions: 0, waiting: 0, decide: 0)

        func makeDelta(instanceId: String, ph: String, storeId: String, seq: Int64) -> StagedDeltaRecord {
            StagedDeltaRecord(
                instanceId: instanceId,
                principalHash: ph,
                storeId: storeId,
                storeUid: "uid-\(storeId.lowercased())",
                sinceSeq: seq - 1,
                headSeq: seq,
                eventsFloorSeq: 0,
                badges: badges,
                messages: [.object(["id": .string("m-\(seq)"), "body": .string("msg-\(storeId)")])],
                tsMs: clock.now()
            )
        }

        // Stage multiple spaces on pairingA (ending with mixed-case Team-Core so cursor matches case-insensitively)
        // and stage team-core on sibling pairingB.
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "default", seq: 1), forPairingId: pairingA, etag: "e1", etagKey: "k1", nowMs: clock.now())
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "personal", seq: 2), forPairingId: pairingA, etag: "e2", etagKey: "k2", nowMs: clock.now())
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "team-other", seq: 3), forPairingId: pairingA, etag: "e3", etagKey: "k3", nowMs: clock.now())
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "team-core", seq: 4), forPairingId: pairingA, etag: "e4", etagKey: "k4", nowMs: clock.now())
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "Team-Core", seq: 5), forPairingId: pairingA, etag: "e5", etagKey: "k5", nowMs: clock.now())
        try cache.stageDelta(makeDelta(instanceId: "inst_b", ph: phBob, storeId: "team-core", seq: 9), forPairingId: pairingB, etag: "eb", etagKey: "kb", nowMs: clock.now())

        let dirA = try cache.pairingDirectory(for: pairingA)
        let deltasA = dirA.appendingPathComponent("deltas.json")
        let cursorA = dirA.appendingPathComponent("cursor.json")
        let dirB = try cache.pairingDirectory(for: pairingB)
        let cursorB = dirB.appendingPathComponent("cursor.json")

        // Invalid storeId throws BackgroundCacheError.invalidStoreId and never wipes or bumps clearGeneration.
        let genBeforeInvalid = cache.clearGeneration(forPairingId: pairingA)
        for bad in ["", "   ", "all", "../x", "Team-Core", " team-core ", "a/b", "a:b", "café", "a" + String(repeating: "b", count: 64)] {
            XCTAssertThrowsError(
                try cache.clearStagedDeltas(forPairingId: pairingA, storeId: bad, resetCursor: true),
                "expected invalidStoreId for \(bad.debugDescription)"
            ) { err in
                XCTAssertEqual(err as? BackgroundCacheError, .invalidStoreId(bad))
            }
        }
        XCTAssertEqual(cache.clearGeneration(forPairingId: pairingA), genBeforeInvalid)
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).map(\.storeId),
            ["default", "personal", "team-other", "team-core", "Team-Core"]
        )
        XCTAssertTrue(FileManager.default.fileExists(atPath: cursorA.path))

        // Purge team-core on pairingA (uppercase pairingId canonicalized): bumps clearGeneration,
        // removes only team-core/Team-Core, deletes matching cursor.json, leaves pairingB untouched.
        let genB = cache.clearGeneration(forPairingId: pairingB)
        try cache.clearStagedDeltas(forPairingId: pairingA.uppercased(), storeId: "team-core", resetCursor: true)
        let genAfter = cache.clearGeneration(forPairingId: pairingA)
        XCTAssertNotEqual(genAfter, genBeforeInvalid)
        XCTAssertEqual(cache.clearGeneration(forPairingId: pairingB), genB)
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).map(\.storeId),
            ["default", "personal", "team-other"]
        )
        XCTAssertTrue(FileManager.default.fileExists(atPath: deltasA.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: cursorA.path))
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingB, expectedInstanceId: "inst_b", expectedPrincipalHash: phBob, nowMs: clock.now()).map(\.storeId),
            ["team-core"]
        )
        XCTAssertTrue(FileManager.default.fileExists(atPath: cursorB.path))
        XCTAssertEqual(try cache.cursor(forPairingId: pairingB).storeId, "team-core")

        // Stale in-flight stageDelta carrying pre-purge clearGeneration is rejected.
        let staleStaged = try cache.stageDelta(
            makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "team-core", seq: 6),
            forPairingId: pairingA,
            etag: "e6",
            etagKey: "k6",
            nowMs: clock.now(),
            expectedClearGeneration: genBeforeInvalid
        )
        XCTAssertFalse(staleStaged)
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).map(\.storeId),
            ["default", "personal", "team-other"]
        )
        XCTAssertFalse(FileManager.default.fileExists(atPath: cursorA.path))

        // Idempotent second purge preserves remaining spaces; fresh stageDelta with current gen succeeds.
        try cache.clearStagedDeltas(forPairingId: pairingA, storeId: "team-core", resetCursor: true)
        let genCurrent = cache.clearGeneration(forPairingId: pairingA)
        XCTAssertTrue(try cache.stageDelta(
            makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "team-core", seq: 7),
            forPairingId: pairingA,
            etag: "e7",
            etagKey: "k7",
            nowMs: clock.now(),
            expectedClearGeneration: genCurrent
        ))

        // resetCursor: false keeps a matching cursor.json while dropping team-core deltas.
        try cache.clearStagedDeltas(forPairingId: pairingA, storeId: "team-core", resetCursor: false)
        XCTAssertTrue(FileManager.default.fileExists(atPath: cursorA.path))
        XCTAssertEqual(try cache.cursor(forPairingId: pairingA).storeId, "team-core")

        // Non-matching cursor.json is preserved when resetCursor: true.
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "team-core", seq: 8), forPairingId: pairingA, etag: "e8", etagKey: "k8", nowMs: clock.now())
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "personal", seq: 10), forPairingId: pairingA, etag: "e10", etagKey: "k10", nowMs: clock.now())
        try cache.clearStagedDeltas(forPairingId: pairingA, storeId: "team-core", resetCursor: true)
        XCTAssertTrue(FileManager.default.fileExists(atPath: cursorA.path))
        XCTAssertEqual(try cache.cursor(forPairingId: pairingA).storeId, "personal")
        XCTAssertEqual(try cache.cursor(forPairingId: pairingA).sinceSeq, 10)
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).map(\.storeId),
            ["default", "personal", "team-other", "personal"]
        )

        // Removing the sole remaining space deletes deltas.json.
        try cache.clearStagedDeltas(forPairingId: pairingA, resetCursor: true)
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "team-core", seq: 11), forPairingId: pairingA, etag: "e11", etagKey: "k11", nowMs: clock.now())
        try cache.clearStagedDeltas(forPairingId: pairingA, storeId: "team-core", resetCursor: true)
        XCTAssertFalse(FileManager.default.fileExists(atPath: deltasA.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: cursorA.path))

        // Corrupt deltas.json and corrupt cursor.json are removed on single-space purge.
        try Data("{not-json".utf8).write(to: deltasA)
        try Data("{not-json".utf8).write(to: cursorA)
        try cache.clearStagedDeltas(forPairingId: pairingA, storeId: "team-core", resetCursor: true)
        XCTAssertFalse(FileManager.default.fileExists(atPath: deltasA.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: cursorA.path))

        // Partially corrupt deltas.json drops the malformed entry while keeping valid sibling space.
        try cache.stageDelta(makeDelta(instanceId: "inst_a", ph: phAlice, storeId: "default", seq: 12), forPairingId: pairingA, etag: "e12", etagKey: "k12", nowMs: clock.now())
        var rawArr = try XCTUnwrap(JSONValue.parse(data: Data(contentsOf: deltasA), maxBytes: 64 * 1024, rejectTier1Keys: true).arrayValue)
        rawArr.append(.object(["broken": .string("team-core-secret")]))
        try JSONValue.array(rawArr).encodeData().write(to: deltasA)
        try cache.clearStagedDeltas(forPairingId: pairingA, storeId: "team-core", resetCursor: true)
        let rewritten = try String(decoding: Data(contentsOf: deltasA), as: UTF8.self)
        XCTAssertFalse(rewritten.contains("team-core-secret"))
        XCTAssertEqual(
            try cache.peekStagedDeltas(forPairingId: pairingA, expectedInstanceId: "inst_a", expectedPrincipalHash: phAlice, nowMs: clock.now()).map(\.storeId),
            ["default"]
        )

        // Full-pairing clear (storeId: nil, resetCursor: false) preserves cursor.json and clears deltas.json.
        try cache.clearStagedDeltas(forPairingId: pairingA, storeId: nil, resetCursor: false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: deltasA.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: cursorA.path))

        // NotificationDeepLink filter parity: only exact (canonical pairingId, route.store) matches.
        let candidates: [(id: String, link: NotificationDeepLink)] = [
            ("a-nil", try NotificationDeepLink(pairingId: pairingA, route: try InstanceRoute(view: "chat"))),
            ("a-default", try NotificationDeepLink(pairingId: pairingA, route: try InstanceRoute(view: "chat", store: "default"))),
            ("a-personal", try NotificationDeepLink(pairingId: pairingA, route: try InstanceRoute(view: "chat", store: "personal"))),
            ("a-other", try NotificationDeepLink(pairingId: pairingA, route: try InstanceRoute(view: "chat", store: "team-other"))),
            ("a-target", try NotificationDeepLink(pairingId: pairingA.uppercased(), route: try InstanceRoute(view: "chat", store: "team-core"))),
            ("b-target", try NotificationDeepLink(pairingId: pairingB, route: try InstanceRoute(view: "chat", store: "team-core"))),
        ]
        let removedIds = candidates.compactMap { item -> String? in
            let parsed = NotificationDeepLink.parse(userInfo: [NotificationDeepLink.userInfoKey: item.link.toUserInfo()])
            return (parsed?.pairingId == pairingA && parsed?.route.store == "team-core") ? item.id : nil
        }
        XCTAssertEqual(removedIds, ["a-target"])
    }

    func testZoneAWipeSpacePartitionDecodeValidation() throws {
        func decodeWipe(_ argsJSON: String) throws -> ZoneARequest {
            let env = try BridgeEnvelope.parse(
                data: Data("{\"v\":1,\"id\":\"1\",\"op\":\"instance.wipeSpacePartition\",\"args\":\(argsJSON)}".utf8)
            )
            return try ZoneARequest.decode(env)
        }

        XCTAssertEqual(
            try decodeWipe("{\"pairingId\":\"\(pairingA)\",\"storeId\":\"team-core\"}"),
            .instanceWipeSpacePartition(pairingId: pairingA, storeId: "team-core")
        )
        XCTAssertEqual(
            try decodeWipe("{\"pairingId\":\"\(pairingA.uppercased())\",\"storeId\":\"s_1.2-3\"}"),
            .instanceWipeSpacePartition(pairingId: pairingA, storeId: "s_1.2-3")
        )

        let tooLong = "a" + String(repeating: "b", count: 64)
        let badArgsList = [
            "{}",
            "{\"storeId\":\"team-core\"}",
            "{\"pairingId\":\"\",\"storeId\":\"team-core\"}",
            "{\"pairingId\":\"not-a-uuid\",\"storeId\":\"team-core\"}",
            "{\"pairingId\":\" \(pairingA) \",\"storeId\":\"team-core\"}",
            "{\"pairingId\":\"11111111-1111-1111-8111-111111111111\",\"storeId\":\"team-core\"}",
            "{\"pairingId\":\"11111111-1111-4111-c111-111111111111\",\"storeId\":\"team-core\"}",
            "{\"pairingId\":123,\"storeId\":\"team-core\"}",
            "{\"pairingId\":null,\"storeId\":\"team-core\"}",
            "{\"pairingId\":\"\(pairingA)\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":null}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"   \"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\" team-core\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"team-core \"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"Team-Core\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"TEAM\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"all\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"default\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"personal\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"Default\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"Personal\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"../x\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"team/x\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"team\\\\x\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"team:x\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"-team\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\".team\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"_team\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"café\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":\"\(tooLong)\"}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":123}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":true}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":[]}",
            "{\"pairingId\":\"\(pairingA)\",\"storeId\":{}}",
        ]
        for badArgs in badArgsList {
            XCTAssertThrowsError(try decodeWipe(badArgs), "expected invalidArguments for \(badArgs)") { err in
                guard case BridgeError.invalidArguments = err else {
                    return XCTFail("expected invalidArguments for \(badArgs), got \(err)")
                }
            }
        }
    }

    func testBackgroundOutboxPerSpaceWipeValidationIsolationPayloadSafetyAndLegacyState() async throws {
        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        let serverB = try NormalizedServerURL.parse("https://b.example.com")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", accessToken: "acc_a", refreshToken: "ref_a", nowMs: clock.now()))
        try credStore.save(makeCredentials(pairingId: pairingB, instanceId: "inst_b", serverURL: serverB, deviceId: "dev_b", accessToken: "acc_b", refreshToken: "ref_b", nowMs: clock.now()))
        let phAlice = PrincipalHash.compute("human:alice")

        let transport = BGTestHTTPTransport { _ in
            HTTPResponse(statusCode: 200, body: Data("{\"status\":\"committed\",\"seq\":10}".utf8))
        }
        let dispatcher = BGTestUploadDispatcher { _, _ in
            .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":11}".utf8)))
        }
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: transport),
            nowMs: { clock.now() }
        )
        let outbox = BackgroundOutboxEngine(
            cache: cache,
            transport: transport,
            uploadDispatcher: dispatcher,
            tokenProvider: tokens,
            nowMs: { clock.now() }
        )

        // 1. Absent state.json and invalid inputs are zero-write (no dirs/locks/files) and zero-cancelAll.
        let initialRootEntries = try FileManager.default.contentsOfDirectory(atPath: root.path)
        XCTAssertTrue(initialRootEntries.isEmpty)
        await outbox.wipe(pairingId: pairingA, storeId: "team-core")
        await outbox.wipe(pairingId: "not-a-uuid", storeId: "team-core")
        await outbox.wipe(pairingId: pairingA, storeId: "default")
        await outbox.wipe(pairingId: pairingA, storeId: "personal")
        await outbox.wipe(pairingId: pairingA, storeId: "all")
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: root.path), [])
        XCTAssertTrue(dispatcher.cancelledSessions().isEmpty)

        // 2. Settle & drain mixed-case team-core + sibling ops to populate settledOpStores,
        //    then settle (without draining) another batch, then enqueue pending items across spaces and pairingB.
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-drained-core", storeId: "Team-Core", door: .twoWay, kind: "commit", createdAtMs: clock.now(), payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-drained-sib", storeId: "team-ml", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 1, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-drained-default", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 2, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-drained-personal", storeId: "personal", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 3, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        let drainedFlush = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(drainedFlush.count, 4)
        let drained = try await outbox.drainReceipts(pairingId: pairingA)
        XCTAssertEqual(drained.count, 4)

        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-rcpt-core", storeId: "TEAM-CORE", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 4, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-rcpt-sib", storeId: "team-ml", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 5, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        _ = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")

        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-pend-core-lower", storeId: "team-core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 6, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-pend-core-mixed", storeId: "Team-Core", door: .twoWay, kind: "blob", createdAtMs: clock.now() + 7, payload: .blob(data: Data("core-blob".utf8), mimeType: "text/plain", filename: "a.txt", blobId: nil)),
            try BackgroundOutboxHandoff(clientOpId: "op-pend-default", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 8, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-pend-personal", storeId: "personal", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 9, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-pend-sib", storeId: "team-ml", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 10, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        _ = try await outbox.handoff(pairingId: pairingB, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-b-core", storeId: "team-core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 11, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_b", principalHash: phAlice)

        let dirA = try cache.outboxDirectory(for: pairingA)
        let stateURLA = dirA.appendingPathComponent("state.json")
        let payloadsDirA = dirA.appendingPathComponent("payloads", isDirectory: true)
        let stateURLB = try cache.outboxDirectory(for: pairingB).appendingPathComponent("state.json")
        let stateBBefore = try Data(contentsOf: stateURLB)

        // Inject unsafe payloadFile names, a shared payloadFile, a pending-linked settledOpId,
        // and an untagged legacy settledOpId into state.json.
        let escapeSentinel = dirA.appendingPathComponent("keep-outside.txt")
        try Data("outside".utf8).write(to: escapeSentinel)
        let nestedDir = payloadsDirA.appendingPathComponent("nested", isDirectory: true)
        try FileManager.default.createDirectory(at: nestedDir, withIntermediateDirectories: true)
        let nestedSentinel = nestedDir.appendingPathComponent("keep.json")
        try Data("nested".utf8).write(to: nestedSentinel)
        let backslashSentinel = payloadsDirA.appendingPathComponent("a\\b.json")
        try Data("backslash".utf8).write(to: backslashSentinel)

        var rawState = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any])
        var rawPending = try XCTUnwrap(rawState["pending"] as? [[String: Any]])
        let sibPayload = try XCTUnwrap(rawPending.first(where: { $0["clientOpId"] as? String == "op-pend-sib" })?["payloadFile"] as? String)
        let defaultPayload = try XCTUnwrap(rawPending.first(where: { $0["clientOpId"] as? String == "op-pend-default" })?["payloadFile"] as? String)
        let personalPayload = try XCTUnwrap(rawPending.first(where: { $0["clientOpId"] as? String == "op-pend-personal" })?["payloadFile"] as? String)
        let coreLowerPayload = try XCTUnwrap(rawPending.first(where: { $0["clientOpId"] as? String == "op-pend-core-lower" })?["payloadFile"] as? String)
        let coreMixedPayload = try XCTUnwrap(rawPending.first(where: { $0["clientOpId"] as? String == "op-pend-core-mixed" })?["payloadFile"] as? String)
        let template = try XCTUnwrap(rawPending.first(where: { $0["clientOpId"] as? String == "op-pend-core-lower" }))
        for (idx, file) in ["", ".", "..", "../keep-outside.txt", "nested/keep.json", "a\\b.json", sibPayload].enumerated() {
            var copy = template
            copy["clientOpId"] = "op-unsafe-\(idx)"
            copy["payloadFile"] = file
            rawPending.append(copy)
        }
        rawState["pending"] = rawPending
        var rawSettled = try XCTUnwrap(rawState["settledOpIds"] as? [String])
        rawSettled.append(contentsOf: ["op-pend-core-lower", "op-legacy-untagged"])
        rawState["settledOpIds"] = rawSettled
        var rawStores = try XCTUnwrap(rawState["settledOpStores"] as? [String: String])
        rawStores["op-rcpt-core"] = nil
        rawStores["op-drained-core"] = "Team-Core"
        rawState["settledOpStores"] = rawStores
        try JSONSerialization.data(withJSONObject: rawState, options: [.sortedKeys]).write(to: stateURLA)

        // Invalid/protected inputs and non-matching space must not rewrite state.json or call cancelAll.
        let pastDate = Date(timeIntervalSince1970: 1_700_000_000)
        try FileManager.default.setAttributes([.modificationDate: pastDate], ofItemAtPath: stateURLA.path)
        let bytesBefore = try Data(contentsOf: stateURLA)
        let tooLong = "a" + String(repeating: "b", count: 64)
        for badStore in ["", "   ", " team-core", "team-core ", "Team-Core", "all", "default", "personal", "../x", "team/x", "-bad", "café", tooLong, "team-absent"] {
            await outbox.wipe(pairingId: pairingA, storeId: badStore)
        }
        for badPairing in ["", "not-a-uuid", "11111111-1111-1111-8111-111111111111", " \(pairingA) "] {
            await outbox.wipe(pairingId: badPairing, storeId: "team-core")
        }
        XCTAssertEqual(try Data(contentsOf: stateURLA), bytesBefore)
        XCTAssertEqual(
            try FileManager.default.attributesOfItem(atPath: stateURLA.path)[.modificationDate] as? Date,
            pastDate
        )
        XCTAssertTrue(dispatcher.cancelledSessions().isEmpty)

        // 3. Wipe team-core (uppercase pairingId accepted & canonicalized).
        await outbox.wipe(pairingId: pairingA.uppercased(), storeId: "team-core")
        XCTAssertTrue(dispatcher.cancelledSessions().isEmpty, "queued-only wipe must not call cancelAll")

        let after = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any])
        let afterPendingIds = try XCTUnwrap(after["pending"] as? [[String: Any]]).compactMap { $0["clientOpId"] as? String }
        XCTAssertEqual(afterPendingIds, ["op-pend-default", "op-pend-personal", "op-pend-sib"])
        let afterReceipts = try await outbox.peekReceipts(pairingId: pairingA)
        XCTAssertEqual(afterReceipts.map(\.clientOpId), ["op-rcpt-sib"])
        let afterSettled = try XCTUnwrap(after["settledOpIds"] as? [String])
        XCTAssertEqual(
            afterSettled,
            ["op-drained-sib", "op-drained-default", "op-drained-personal", "op-rcpt-sib", "op-legacy-untagged"]
        )
        let afterStores = try XCTUnwrap(after["settledOpStores"] as? [String: String])
        XCTAssertEqual(
            afterStores,
            [
                "op-drained-sib": "team-ml",
                "op-drained-default": "default",
                "op-drained-personal": "personal",
                "op-rcpt-sib": "team-ml",
            ]
        )

        // Safe unshared payloads deleted; shared, retained, and unsafe/traversal targets preserved.
        XCTAssertFalse(FileManager.default.fileExists(atPath: payloadsDirA.appendingPathComponent(coreLowerPayload).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: payloadsDirA.appendingPathComponent(coreMixedPayload).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: payloadsDirA.appendingPathComponent(sibPayload).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: payloadsDirA.appendingPathComponent(defaultPayload).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: payloadsDirA.appendingPathComponent(personalPayload).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: escapeSentinel.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: nestedSentinel.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: backslashSentinel.path))
        XCTAssertEqual(try Data(contentsOf: stateURLB), stateBBefore)

        // Idempotent second wipe is zero-write.
        try FileManager.default.setAttributes([.modificationDate: pastDate], ofItemAtPath: stateURLA.path)
        await outbox.wipe(pairingId: pairingA, storeId: "team-core")
        XCTAssertEqual(
            try FileManager.default.attributesOfItem(atPath: stateURLA.path)[.modificationDate] as? Date,
            pastDate
        )

        // 4. Legacy state.json lacking settledOpStores decodes cleanly and preserves untagged settledOpIds.
        var legacy = after
        legacy.removeValue(forKey: "settledOpStores")
        try JSONSerialization.data(withJSONObject: legacy, options: [.sortedKeys]).write(to: stateURLA)
        await outbox.wipe(pairingId: pairingA, storeId: "team-ml")
        let afterLegacy = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any])
        XCTAssertEqual(
            try XCTUnwrap(afterLegacy["pending"] as? [[String: Any]]).compactMap { $0["clientOpId"] as? String },
            ["op-pend-default", "op-pend-personal"]
        )
        XCTAssertEqual(try XCTUnwrap(afterLegacy["undeliveredReceipts"] as? [[String: Any]]).count, 0)
        XCTAssertEqual(
            try XCTUnwrap(afterLegacy["settledOpIds"] as? [String]),
            ["op-drained-sib", "op-drained-default", "op-drained-personal", "op-legacy-untagged"]
        )
        XCTAssertNil(afterLegacy["settledOpStores"])

        // 5. Trimming settledOpIds past maxOutboxReceipts evicts matching settledOpStores keys.
        let cap = ImpromptuConstants.maxOutboxReceipts
        let seededIds = (0..<cap).map { "op-seed-\($0)" }
        let seededStores = Dictionary(uniqueKeysWithValues: seededIds.map { ($0, "team-cap") })
        let seededState: [String: Any] = [
            "pending": [],
            "undeliveredReceipts": [],
            "settledOpIds": seededIds,
            "settledOpStores": seededStores,
        ]
        try JSONSerialization.data(withJSONObject: seededState, options: [.sortedKeys]).write(to: stateURLA)
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-new-0", storeId: "Team-New", door: .twoWay, kind: "hint", createdAtMs: clock.now() + 20, payload: .hint),
            try BackgroundOutboxHandoff(clientOpId: "op-new-1", storeId: "team-new", door: .twoWay, kind: "hint", createdAtMs: clock.now() + 21, payload: .hint),
        ], instanceId: "inst_a", principalHash: phAlice)
        let trimFlush = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(trimFlush.count, 2)
        let trimmed = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any])
        let trimmedIds = try XCTUnwrap(trimmed["settledOpIds"] as? [String])
        let trimmedStores = try XCTUnwrap(trimmed["settledOpStores"] as? [String: String])
        XCTAssertEqual(trimmedIds.count, cap)
        XCTAssertEqual(trimmedStores.count, cap)
        XCTAssertNil(trimmedStores["op-seed-0"])
        XCTAssertNil(trimmedStores["op-seed-1"])
        XCTAssertEqual(trimmedStores["op-seed-2"], "team-cap")
        XCTAssertEqual(trimmedStores["op-new-0"], "team-new")
        XCTAssertEqual(trimmedStores["op-new-1"], "team-new")
    }

    func testBackgroundOutboxPerSpaceWipeInFlightConcurrencyAndGenerationSafety() async throws {
        final class SpaceWipeDispatcher: BackgroundUploadDispatching, @unchecked Sendable {
            private let lock = NSLock()
            private var uploads: [String] = []
            private var cancels: [(pairingId: String, sessionId: String, reattach: Bool)] = []
            private var onUpload: (@Sendable (BackgroundUploadRequest) async -> BackgroundUploadResult)?
            private var onCancel: (@Sendable (Bool) async -> Void)?

            func setOnUpload(_ hook: (@Sendable (BackgroundUploadRequest) async -> BackgroundUploadResult)?) {
                lock.withLock { onUpload = hook }
            }

            func setOnCancel(_ hook: (@Sendable (Bool) async -> Void)?) {
                lock.withLock { onCancel = hook }
            }

            func uploadedIds() -> [String] { lock.withLock { uploads } }
            func recordedCancels() -> [(pairingId: String, sessionId: String, reattach: Bool)] { lock.withLock { cancels } }
            func reset() {
                lock.withLock {
                    uploads.removeAll()
                    cancels.removeAll()
                }
            }

            func enqueueUpload(_ request: BackgroundUploadRequest) async throws -> BackgroundUploadResult {
                let hook = lock.withLock {
                    uploads.append(request.clientOpId)
                    return onUpload
                }
                if let hook { return await hook(request) }
                return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":50}".utf8)))
            }

            func cancelAll(pairingId: String, sessionIdentifier: String, reattachIfNeeded: Bool) async {
                let hook = lock.withLock {
                    cancels.append((pairingId, sessionIdentifier, reattachIfNeeded))
                    return onCancel
                }
                if let hook { await hook(reattachIfNeeded) }
            }
        }

        let clock = BGTestClock()
        let root = try makeTempDir()
        let cache = AppGroupDeltaCache(rootURL: root)
        let credStore = InMemoryCredentialStore()
        let serverA = try NormalizedServerURL.parse("https://a.example.com")
        try credStore.save(makeCredentials(pairingId: pairingA, instanceId: "inst_a", serverURL: serverA, deviceId: "dev_a", accessToken: "acc_a", refreshToken: "ref_a", nowMs: clock.now()))
        let phAlice = PrincipalHash.compute("human:alice")
        let targetPairing = pairingA

        let transport = BGTestHTTPTransport { _ in HTTPResponse(statusCode: 404) }
        let dispatcher = SpaceWipeDispatcher()
        let tokens = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: ImpromptuAPIClient(transport: transport),
            nowMs: { clock.now() }
        )
        let outbox = BackgroundOutboxEngine(
            cache: cache,
            transport: transport,
            uploadDispatcher: dispatcher,
            tokenProvider: tokens,
            nowMs: { clock.now() }
        )
        let dirA = try cache.outboxDirectory(for: pairingA)
        let stateURLA = dirA.appendingPathComponent("state.json")
        let payloadsDirA = dirA.appendingPathComponent("payloads", isDirectory: true)

        // 1. Wiping ONLY queued team-core entries mid-flush while sibling upload is inflight:
        //    no generation bump, no cancelAll, sibling inflight + trailing sibling settle,
        //    and wiped queued entries are skipped before probeOp and enqueueUpload.
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-sib-1", storeId: "team-ml", door: .twoWay, kind: "commit", createdAtMs: clock.now(), payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-core-hint", storeId: "team-core", door: .twoWay, kind: "hint", createdAtMs: clock.now() + 1, payload: .hint),
            try BackgroundOutboxHandoff(clientOpId: "op-core-probe", storeId: "Team-Core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 2, needsProbe: true, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-core-upload", storeId: "team-core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 3, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-sib-2", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 4, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)

        dispatcher.setOnUpload { req in
            if req.clientOpId == "op-sib-1" {
                await outbox.wipe(pairingId: targetPairing, storeId: "team-core")
            }
            return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":60}".utf8)))
        }
        let settled1 = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertEqual(settled1.map(\.clientOpId), ["op-sib-1", "op-sib-2"])
        XCTAssertEqual(dispatcher.uploadedIds(), ["op-sib-1", "op-sib-2"])
        XCTAssertTrue(dispatcher.recordedCancels().isEmpty)
        XCTAssertTrue(transport.requests().filter { $0.url.path.contains("/api/ops/") }.isEmpty)
        _ = try await outbox.drainReceipts(pairingId: pairingA)

        // Also verify a deferred sibling .inflight stays .inflight with active session when wiping a queued space.
        dispatcher.reset()
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-sib-def", storeId: "team-ml", door: .twoWay, kind: "blob", createdAtMs: clock.now() + 10, payload: .blob(data: Data("sib-blob".utf8), mimeType: "text/plain", filename: nil, blobId: nil)),
        ], instanceId: "inst_a", principalHash: phAlice)
        dispatcher.setOnUpload { _ in .deferredToSystem }
        _ = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(cache.hasActiveBackgroundSession(forPairingId: pairingA))
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-core-q", storeId: "team-core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 11, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        await outbox.wipe(pairingId: pairingA, storeId: "team-core")
        XCTAssertTrue(dispatcher.recordedCancels().isEmpty)
        XCTAssertTrue(cache.hasActiveBackgroundSession(forPairingId: pairingA))
        let midState = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any])
        let midPending = try XCTUnwrap(midState["pending"] as? [[String: Any]])
        XCTAssertEqual(midPending.count, 1)
        XCTAssertEqual(midPending[0]["status"] as? String, "inflight")
        let sibDefPayload = try XCTUnwrap(midPending[0]["payloadFile"] as? String)

        // 2. Wiping an .inflight team-core entry mid-flush: captures reattach=true, bumps generation
        //    (aborting flush before trailing sibling), resets retained sibling .inflight to .queued + needsProbe=true
        //    (keeping its payloadFile), calls cancelAll, clears active session, and ignores late completion.
        dispatcher.reset()
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-core-inf", storeId: "team-core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 12, payload: .commit(preconditions: [], ops: [])),
            try BackgroundOutboxHandoff(clientOpId: "op-sib-after", storeId: "default", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 13, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        let preInfState = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any])
        let coreInfPayload = try XCTUnwrap(
            (preInfState["pending"] as? [[String: Any]])?
                .first(where: { $0["clientOpId"] as? String == "op-core-inf" })?["payloadFile"] as? String
        )
        dispatcher.setOnUpload { req in
            if req.clientOpId == "op-sib-def" {
                return .deferredToSystem
            }
            if req.clientOpId == "op-core-inf" {
                // Force sibling needsProbe=false on disk so the wipe reset is directly observable.
                if var st = try? JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any],
                   var pend = st["pending"] as? [[String: Any]],
                   let idx = pend.firstIndex(where: { $0["clientOpId"] as? String == "op-sib-def" }) {
                    pend[idx]["needsProbe"] = false
                    st["pending"] = pend
                    try? JSONSerialization.data(withJSONObject: st).write(to: stateURLA)
                }
                // Clear marker to confirm reattach also captures persisted .inflight state before mutation.
                try? cache.setBackgroundSessionActive(false, forPairingId: targetPairing)
                await outbox.wipe(pairingId: targetPairing, storeId: "team-core")
                return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":70}".utf8)))
            }
            return .completed(HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":71}".utf8)))
        }
        let settled2 = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(settled2.isEmpty, "generation bump must abort in-flight flush without settling wiped or trailing op")
        XCTAssertEqual(dispatcher.uploadedIds(), ["op-sib-def", "op-core-inf"])
        XCTAssertEqual(dispatcher.recordedCancels().count, 1)
        XCTAssertEqual(dispatcher.recordedCancels().first?.pairingId, pairingA)
        XCTAssertEqual(dispatcher.recordedCancels().first?.reattach, true)
        XCTAssertFalse(cache.hasActiveBackgroundSession(forPairingId: pairingA))
        XCTAssertFalse(FileManager.default.fileExists(atPath: payloadsDirA.appendingPathComponent(coreInfPayload).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: payloadsDirA.appendingPathComponent(sibDefPayload).path))

        let postInf = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: stateURLA)) as? [String: Any])
        let postPending = try XCTUnwrap(postInf["pending"] as? [[String: Any]])
        XCTAssertEqual(postPending.compactMap { $0["clientOpId"] as? String }, ["op-sib-def", "op-sib-after"])
        XCTAssertEqual(postPending[0]["status"] as? String, "queued")
        XCTAssertEqual(postPending[0]["needsProbe"] as? Bool, true)

        // Late background upload completion for the wiped op returns nil and records no receipt.
        let late = await outbox.recordBackgroundUploadCompletion(
            pairingId: pairingA,
            clientOpId: "op-core-inf",
            response: HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":72}".utf8)),
            errorDescription: nil
        )
        XCTAssertNil(late)
        let receiptsAfterLate = try await outbox.peekReceipts(pairingId: pairingA)
        XCTAssertTrue(receiptsAfterLate.isEmpty)

        // 3. Guard setBackgroundSessionActive(false) when (a) a new .inflight starts during cancelAll,
        //    (b) generation advances during cancelAll, and (c) clear it when neither occurs.
        await outbox.wipe(pairingId: pairingA)
        dispatcher.reset()
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-g1", storeId: "team-core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 20, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        dispatcher.setOnUpload { _ in .deferredToSystem }
        _ = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(cache.hasActiveBackgroundSession(forPairingId: pairingA))
        let freshItem = try BackgroundOutboxHandoff(clientOpId: "op-g1-new", storeId: "team-ml", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 21, payload: .commit(preconditions: [], ops: []))
        dispatcher.setOnCancel { _ in
            _ = try? await outbox.handoff(pairingId: targetPairing, items: [freshItem], instanceId: "inst_a", principalHash: phAlice)
            _ = await outbox.flush(pairingId: targetPairing, serverURL: serverA, expectedInstanceId: "inst_a")
        }
        await outbox.wipe(pairingId: pairingA, storeId: "team-core")
        dispatcher.setOnCancel(nil)
        XCTAssertTrue(cache.hasActiveBackgroundSession(forPairingId: pairingA), "must not clear active flag while a new inflight entry exists")

        // (b) Generation advances during cancelAll (with no remaining inflight entry).
        dispatcher.setOnCancel { _ in
            dispatcher.setOnCancel(nil)
            await outbox.cancelInFlight(pairingId: targetPairing)
            try? cache.setBackgroundSessionActive(true, forPairingId: targetPairing)
        }
        await outbox.wipe(pairingId: pairingA, storeId: "team-ml")
        XCTAssertTrue(cache.hasActiveBackgroundSession(forPairingId: pairingA), "stale generation must not clear active flag")

        // (c) Normal inflight wipe clears active flag.
        _ = try await outbox.handoff(pairingId: pairingA, items: [
            try BackgroundOutboxHandoff(clientOpId: "op-g2", storeId: "team-core", door: .twoWay, kind: "commit", createdAtMs: clock.now() + 22, payload: .commit(preconditions: [], ops: [])),
        ], instanceId: "inst_a", principalHash: phAlice)
        _ = await outbox.flush(pairingId: pairingA, serverURL: serverA, expectedInstanceId: "inst_a")
        XCTAssertTrue(cache.hasActiveBackgroundSession(forPairingId: pairingA))
        await outbox.wipe(pairingId: pairingA, storeId: "team-core")
        XCTAssertFalse(cache.hasActiveBackgroundSession(forPairingId: pairingA))
    }
}
