import Foundation
import XCTest
@testable import ImpromptuIOSCore

private final class DirectLockedBox<Value>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: Value

    init(_ initial: Value) {
        self.storage = initial
    }

    var value: Value {
        lock.withLock { storage }
    }

    func withLock<R>(_ body: (inout Value) throws -> R) rethrows -> R {
        try lock.withLock { try body(&storage) }
    }
}

private final class MockDirectStoreTransport: StoreHttpTransport, @unchecked Sendable {
    typealias DataHandler = @Sendable (URLRequest, Int) async throws -> (Data, HTTPURLResponse)
    typealias StreamHandler = @Sendable (URLRequest, Int) async throws -> (HTTPURLResponse, AsyncThrowingStream<Data, any Error>)

    private let lock = NSLock()
    private var recordedDataRequests: [URLRequest] = []
    private var recordedStreamRequests: [URLRequest] = []
    private var invalidations = 0
    private var dataHandler: DataHandler
    private var streamHandler: StreamHandler

    init(
        dataHandler: @escaping DataHandler = { req, _ in
            (Data(), makeDirectHTTPResponse(url: req.url!, status: 404))
        },
        streamHandler: @escaping StreamHandler = { req, _ in
            (makeDirectHTTPResponse(url: req.url!, status: 500), AsyncThrowingStream { $0.finish() })
        }
    ) {
        self.dataHandler = dataHandler
        self.streamHandler = streamHandler
    }

    var dataRequests: [URLRequest] { lock.withLock { recordedDataRequests } }
    var streamRequests: [URLRequest] { lock.withLock { recordedStreamRequests } }
    var invalidateCount: Int { lock.withLock { invalidations } }

    func setDataHandler(_ handler: @escaping DataHandler) {
        lock.withLock { dataHandler = handler }
    }

    func setStreamHandler(_ handler: @escaping StreamHandler) {
        lock.withLock { streamHandler = handler }
    }

    func data(for request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let (index, handler) = lock.withLock { () -> (Int, DataHandler) in
            let idx = recordedDataRequests.count
            recordedDataRequests.append(request)
            return (idx, dataHandler)
        }
        return try await handler(request, index)
    }

    func stream(
        for request: URLRequest
    ) async throws -> (HTTPURLResponse, AsyncThrowingStream<Data, any Error>) {
        let (index, handler) = lock.withLock { () -> (Int, StreamHandler) in
            let idx = recordedStreamRequests.count
            recordedStreamRequests.append(request)
            return (idx, streamHandler)
        }
        return try await handler(request, index)
    }

    func invalidate() {
        lock.withLock { invalidations += 1 }
    }
}

private func makeDirectHTTPResponse(
    url: URL,
    status: Int,
    headers: [String: String] = [:]
) -> HTTPURLResponse {
    HTTPURLResponse(
        url: url,
        statusCode: status,
        httpVersion: "HTTP/1.1",
        headerFields: headers
    )!
}

private func jsonData(_ object: Any) -> Data {
    try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
}

private func sseFrameData(event: String, id: String? = nil, data: String) -> Data {
    var lines: [String] = ["event: \(event)"]
    if let id {
        lines.append("id: \(id)")
    }
    lines.append("data: \(data)")
    lines.append("")
    lines.append("")
    return Data(lines.joined(separator: "\n").utf8)
}

private func waitUntil(
    timeoutSeconds: TimeInterval = 3.0,
    condition: @escaping @Sendable () async -> Bool
) async -> Bool {
    let deadline = Date().addingTimeInterval(timeoutSeconds)
    while Date() < deadline {
        if await condition() {
            return true
        }
        try? await Task.sleep(nanoseconds: 15_000_000)
    }
    return await condition()
}

final class DirectStoreTransportTests: XCTestCase {
    private var tempDirs: [URL] = []
    private var suiteNames: [String] = []

    override func tearDown() {
        for dir in tempDirs {
            try? FileManager.default.removeItem(at: dir)
        }
        tempDirs.removeAll()
        for suite in suiteNames {
            UserDefaults.standard.removePersistentDomain(forName: suite)
        }
        suiteNames.removeAll()
        super.tearDown()
    }

    private func makeTempDir() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("imp-direct-store-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        tempDirs.append(dir)
        return dir
    }

    private func makeTestDefaults() -> UserDefaults {
        let name = "is.suo.impromptu.tests.\(UUID().uuidString)"
        suiteNames.append(name)
        return UserDefaults(suiteName: name)!
    }

    func testConfigDiscoveryMultiStoreProxiedAndLegacyFallback() async throws {
        let hostURL = try NormalizedServerURL.parse("https://ui.example.com", requireExplicitScheme: true)

        // 1. Multi-store discovery with proxied relative URL + explicit HTTPS store.
        let payload = jsonData([
            "service": "impromptu",
            "role": "ui",
            "ui_version": "0.1.0",
            "asset_manifest_hash": "abc123",
            "activeStoreId": "store_b",
            "stores": [
                ["id": "store_a", "url": "https://store-a.example.com/", "label": "Primary", "proxied": false],
                ["id": "store_b", "url": "/stores/store_b", "label": "Proxied B", "proxied": true],
            ],
        ])
        let discoveryTransport = MockDirectStoreTransport(dataHandler: { req, _ in
            XCTAssertEqual(req.url?.absoluteString, "https://ui.example.com/config.json")
            XCTAssertEqual(req.httpMethod, "GET")
            XCTAssertFalse(req.httpShouldHandleCookies)
            XCTAssertNil(req.value(forHTTPHeaderField: "authorization"))
            XCTAssertNil(req.value(forHTTPHeaderField: StoreHttpProtocol.principalHeader))
            return (payload, makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["Content-Type": "application/json"]))
        })

        let outcome = try await StoreConfigDiscovery.fetch(from: hostURL, transport: discoveryTransport)
        guard case let .direct(config) = outcome else {
            return XCTFail("Expected .direct discovery outcome")
        }
        XCTAssertEqual(config.stores.count, 2)
        XCTAssertEqual(config.activeStoreId, "store_b")
        XCTAssertEqual(config.stores[0].baseURL, "https://store-a.example.com")
        XCTAssertEqual(config.stores[1].baseURL, "https://ui.example.com/stores/store_b")
        XCTAssertEqual(config.stores[1].effectiveLabel, "Proxied B")
        XCTAssertEqual(discoveryTransport.invalidateCount, 0)

        // 2. Legacy fallbacks: 404, 204, HTML SPA fallback, empty stores[], missing stores.
        for status in [404, 204] {
            let legacyTransport = MockDirectStoreTransport(dataHandler: { req, _ in
                (Data(), makeDirectHTTPResponse(url: req.url!, status: status))
            })
            let res = try await StoreConfigDiscovery.fetch(from: hostURL, transport: legacyTransport)
            XCTAssertEqual(res, .legacy)
        }

        let htmlTransport = MockDirectStoreTransport(dataHandler: { req, _ in
            (Data("<!doctype html><html></html>".utf8), makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["Content-Type": "text/html; charset=utf-8"]))
        })
        let htmlRes = try await StoreConfigDiscovery.fetch(from: hostURL, transport: htmlTransport)
        XCTAssertEqual(htmlRes, .legacy)

        let emptyStoresRes = try StoreConfigDiscovery.parseConfigJSON(jsonData(["stores": []]), relativeTo: hostURL)
        XCTAssertEqual(emptyStoresRes, .legacy)
        let omittedStoresRes = try StoreConfigDiscovery.parseConfigJSON(jsonData(["ok": true]), relativeTo: hostURL)
        XCTAssertEqual(omittedStoresRes, .legacy)

        // 3. Fail-closed redirect (302) and 401/403.
        let redirectTransport = MockDirectStoreTransport(dataHandler: { req, _ in
            (Data(), makeDirectHTTPResponse(url: req.url!, status: 302, headers: ["Location": "https://evil.example.com/"]))
        })
        do {
            _ = try await StoreConfigDiscovery.fetch(from: hostURL, transport: redirectTransport)
            XCTFail("Expected redirect to fail closed")
        } catch let err as StoreHttpError {
            XCTAssertTrue(err.isRedirect)
            XCTAssertEqual(err.status, 302)
        }

        let authTransport = MockDirectStoreTransport(dataHandler: { req, _ in
            (Data(), makeDirectHTTPResponse(url: req.url!, status: 401))
        })
        do {
            _ = try await StoreConfigDiscovery.fetch(from: hostURL, transport: authTransport)
            XCTFail("Expected 401 to fail closed")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 401)
            XCTAssertEqual(err.code, .unauthorized)
        }

        // 4. Reject unsafe URLs, duplicate store IDs, bad store IDs, and non-proxied relative paths.
        let badConfigs: [[String: Any]] = [
            ["stores": [["id": "BadUpper", "url": "https://a.example.com"]]],
            ["stores": [["id": "s1", "url": "https://a.example.com"], ["id": "s1", "url": "https://b.example.com"]]],
            ["stores": [["id": "s1", "url": "javascript:alert(1)"]]],
            ["stores": [["id": "s1", "url": "file:///etc/passwd"]]],
            ["stores": [["id": "s1", "url": "https://user:pass@a.example.com"]]],
            ["stores": [["id": "s1", "url": "http://public.example.com"]]],
            ["stores": [["id": "s1", "url": "https://a.example.com?token=secret"]]],
            ["stores": [["id": "s1", "url": "/stores/s1", "proxied": false]]],
            ["stores": [["id": "s1", "url": "/stores/../other", "proxied": true]]],
        ]
        for bad in badConfigs {
            XCTAssertThrowsError(try StoreConfigDiscovery.parseConfigJSON(jsonData(bad), relativeTo: hostURL)) { error in
                XCTAssertTrue(error is DirectStoreError)
            }
        }
    }

    func testMultiStoreSwitchingAndZeroCrossStoreBleed() async throws {
        let tokenStore = InMemoryStoreTokenStore()
        let syncStore = InMemoryStoreSyncStateStore()
        let outboxStore = InMemoryStoreOfflineOutboxStore()
        let profileStore = InMemoryStoreProfileStore()

        let transportA = MockDirectStoreTransport()
        let transportB = MockDirectStoreTransport()
        let events = DirectLockedBox<[DirectStoreSessionEvent]>([])
        let closedAContinuation = DirectLockedBox<AsyncThrowingStream<Data, any Error>.Continuation?>(nil)

        transportA.setDataHandler { req, _ in
            XCTAssertEqual(req.value(forHTTPHeaderField: "authorization"), "Bearer token-store-a")
            XCTAssertEqual(req.value(forHTTPHeaderField: StoreHttpProtocol.principalHeader), "human:alice")
            let etag = "W/\"etag-a-1\""
            if req.value(forHTTPHeaderField: StoreHttpProtocol.ifNoneMatchHeader) == etag {
                return (Data(), makeDirectHTTPResponse(url: req.url!, status: 304, headers: ["ETag": etag]))
            }
            return (
                jsonData(["result": ["store": "alpha", "items": [1, 2]], "body_truncated": false]),
                makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["ETag": etag])
            )
        }
        transportB.setDataHandler { req, _ in
            XCTAssertEqual(req.value(forHTTPHeaderField: "authorization"), "Bearer token-store-b")
            XCTAssertEqual(req.value(forHTTPHeaderField: StoreHttpProtocol.principalHeader), "human:bob")
            XCTAssertNil(req.value(forHTTPHeaderField: StoreHttpProtocol.ifNoneMatchHeader))
            return (
                jsonData(["result": ["store": "beta", "items": [9]], "body_truncated": false]),
                makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "W/\"etag-b-1\""])
            )
        }

        transportA.setStreamHandler { req, _ in
            XCTAssertEqual(req.value(forHTTPHeaderField: "authorization"), "Bearer token-store-a")
            let stream = AsyncThrowingStream<Data, any Error> { cont in
                closedAContinuation.withLock { $0 = cont }
                cont.yield(sseFrameData(
                    event: "hello",
                    data: "{\"store_uid\":\"uid-a\",\"schema_version\":1,\"head_seq\":10,\"events_floor_seq\":1,\"rev_epoch\":\"r1\"}"
                ))
                cont.yield(sseFrameData(
                    event: "store_event",
                    id: "11:uid-a",
                    data: "{\"seq\":11,\"kind\":\"msg\",\"actor\":\"human:alice\",\"target\":\"c1\",\"payload\":{\"v\":1},\"created_at\":1000}"
                ))
            }
            return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
        }
        transportB.setStreamHandler { req, index in
            XCTAssertEqual(req.value(forHTTPHeaderField: "authorization"), "Bearer token-store-b")
            if index == 0 {
                XCTAssertEqual(req.value(forHTTPHeaderField: StoreHttpProtocol.lastEventIdHeader), "99:uid-b")
            }
            let stream = AsyncThrowingStream<Data, any Error> { cont in
                cont.yield(sseFrameData(
                    event: "hello",
                    data: "{\"store_uid\":\"uid-b\",\"schema_version\":2,\"head_seq\":100,\"events_floor_seq\":50,\"rev_epoch\":\"rb\"}"
                ))
                cont.yield(sseFrameData(
                    event: "store_event",
                    id: "100:uid-b",
                    data: "{\"seq\":100,\"kind\":\"msg\",\"actor\":\"human:bob\",\"target\":\"c2\",\"payload\":{\"v\":2},\"created_at\":2000}"
                ))
            }
            return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
        }

        try syncStore.saveCursor(StoreSyncCursor(lastEventId: "99:uid-b", storeUid: "uid-b", schemaVersion: 2, headSeq: 99), storeId: "store_b")

        let discoveryTransport = MockDirectStoreTransport(dataHandler: { req, _ in
            let body = jsonData([
                "activeStoreId": "store_a",
                "stores": [
                    ["id": "store_a", "url": "https://a.example.com", "principal": "human:alice"],
                    ["id": "store_b", "url": "https://b.example.com", "principal": "human:bob"],
                ],
            ])
            return (body, makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["Content-Type": "application/json"]))
        })

        let manager = DirectStoreSessionManager(
            tokenStore: tokenStore,
            syncStateStore: syncStore,
            outboxStore: outboxStore,
            profileStore: profileStore,
            transportFactory: { id in id == "store_a" ? transportA : transportB },
            discoveryTransport: discoveryTransport,
            clientOptionsCustomizer: { opts in
                opts.sleep = { _ in try Task.checkCancellation() }
            },
            onEvent: { ev in events.withLock { $0.append(ev) } }
        )

        let hostURL = try NormalizedServerURL.parse("https://ui.example.com", requireExplicitScheme: true)
        _ = try await manager.discoverAndConfigure(
            from: hostURL,
            authByStoreId: [
                "store_a": .bearer("token-store-a"),
                "store_b": .bearer("token-store-b"),
            ]
        )

        let gotAEvent = await waitUntil {
            events.value.contains {
                if case .storeEvent("store_a", _, "11:uid-a") = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(gotAEvent)

        // Populate ETag cache and local snapshot cache on store_a.
        let readReq = ReadRequest.read(read: .object(["op": .string("get_node"), "id": .string("n1")]))
        let r1 = try await manager.read(readReq, storeId: "store_a")
        XCTAssertFalse(r1.fromCache)
        let r2 = try await manager.read(readReq, storeId: "store_a")
        XCTAssertTrue(r2.fromCache)
        try await manager.setCachedSnapshot(.string("alpha-feed"), key: "feed")

        // Switch to store_b: old SSE on store_a must stop, new SSE uses store_b's cursor & token.
        try await manager.switchStore(to: "store_b")
        let activeAfterSwitch = await manager.activeStoreId
        XCTAssertEqual(activeAfterSwitch, "store_b")

        // Attempting to emit a late event on store_a's closed continuation must not pollute store_b or cursor_b.
        closedAContinuation.value?.yield(sseFrameData(
            event: "store_event",
            id: "12:uid-a",
            data: "{\"seq\":12,\"kind\":\"msg\",\"actor\":\"human:alice\",\"target\":\"c1\",\"payload\":{\"v\":999},\"created_at\":1500}"
        ))
        closedAContinuation.value?.finish()

        let gotBEvent = await waitUntil {
            events.value.contains {
                if case .storeEvent("store_b", _, "100:uid-b") = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(gotBEvent)

        // store_b read must never reuse store_a's ETag or snapshot cache.
        let rB = try await manager.read(readReq, storeId: "store_b")
        XCTAssertFalse(rB.fromCache)
        XCTAssertEqual(rB.data.result.objectValue?["store"]?.stringValue, "beta")
        let bSnap = try await manager.cachedSnapshot(key: "feed", storeId: "store_b")
        XCTAssertNil(bSnap)
        try await manager.setCachedSnapshot(.string("beta-feed"), key: "feed", storeId: "store_b")

        XCTAssertEqual(try syncStore.loadCursor(storeId: "store_a")?.lastEventId, "11:uid-a")
        XCTAssertEqual(try syncStore.loadCursor(storeId: "store_b")?.lastEventId, "100:uid-b")
        XCTAssertFalse(events.value.contains {
            if case .storeEvent("store_a", _, "12:uid-a") = $0 { return true }
            return false
        })

        // Clearing store_a wipes only store_a's credentials, cursor, and snapshot cache.
        try await manager.clearStore("store_a")
        XCTAssertNil(try tokenStore.loadToken(storeId: "store_a"))
        XCTAssertNil(try syncStore.loadCursor(storeId: "store_a"))
        XCTAssertEqual(try tokenStore.loadToken(storeId: "store_b"), "token-store-b")
        XCTAssertEqual(try syncStore.loadCursor(storeId: "store_b")?.lastEventId, "100:uid-b")
        let preservedBSnap = try await manager.cachedSnapshot(key: "feed", storeId: "store_b")
        XCTAssertEqual(preservedBSnap, .string("beta-feed"))
    }

    func testBackgroundForegroundSSELastEventIDResumeAndResync() async throws {
        let syncStore = InMemoryStoreSyncStateStore()
        let transport = MockDirectStoreTransport()
        let events = DirectLockedBox<[DirectStoreSessionEvent]>([])
        let streamAttempt = DirectLockedBox(0)

        transport.setDataHandler { req, _ in
            (
                jsonData(["result": ["ok": true], "body_truncated": false]),
                makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "W/\"e1\""])
            )
        }
        transport.setStreamHandler { req, _ in
            let idx = streamAttempt.withLock {
                let current = $0
                $0 += 1
                return current
            }
            if idx == 0 {
                let stream = AsyncThrowingStream<Data, any Error> { cont in
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"uid-1\",\"schema_version\":1,\"head_seq\":2,\"events_floor_seq\":1,\"rev_epoch\":\"r1\"}"
                    ))
                    cont.yield(sseFrameData(
                        event: "store_event",
                        id: "1:uid-1",
                        data: "{\"seq\":1,\"kind\":\"msg\",\"actor\":\"human:a\",\"target\":\"t\",\"payload\":{},\"created_at\":100}"
                    ))
                    cont.yield(sseFrameData(
                        event: "store_event",
                        id: "2:uid-1",
                        data: "{\"seq\":2,\"kind\":\"msg\",\"actor\":\"human:a\",\"target\":\"t\",\"payload\":{},\"created_at\":200}"
                    ))
                }
                return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
            } else if idx == 1 {
                // Foreground resume must send persisted Last-Event-ID and omit since_seq.
                XCTAssertEqual(req.value(forHTTPHeaderField: StoreHttpProtocol.lastEventIdHeader), "2:uid-1")
                XCTAssertFalse(req.url?.query?.contains("since_seq=") == true)
                let stream = AsyncThrowingStream<Data, any Error> { cont in
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"uid-1\",\"schema_version\":1,\"head_seq\":3,\"events_floor_seq\":1,\"rev_epoch\":\"r1\"}"
                    ))
                    cont.yield(sseFrameData(
                        event: "store_event",
                        id: "3:uid-1",
                        data: "{\"seq\":3,\"kind\":\"msg\",\"actor\":\"human:a\",\"target\":\"t\",\"payload\":{},\"created_at\":300}"
                    ))
                }
                return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
            } else if idx == 2 {
                // Simulate 410 Gone ring-eviction on next resume -> clears cursor and triggers one resync reopen.
                return (makeDirectHTTPResponse(url: req.url!, status: 410), AsyncThrowingStream { $0.finish() })
            } else {
                // Reopen after 410 must omit Last-Event-ID and since_seq, and detect store_uid change on hello.
                XCTAssertNil(req.value(forHTTPHeaderField: StoreHttpProtocol.lastEventIdHeader))
                XCTAssertFalse(req.url?.query?.contains("since_seq=") == true)
                let stream = AsyncThrowingStream<Data, any Error> { cont in
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"uid-2\",\"schema_version\":2,\"head_seq\":1,\"events_floor_seq\":1,\"rev_epoch\":\"r2\"}"
                    ))
                }
                return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
            }
        }

        let manager = DirectStoreSessionManager(
            syncStateStore: syncStore,
            transportFactory: { _ in transport },
            clientOptionsCustomizer: { opts in
                opts.sleep = { _ in try Task.checkCancellation() }
            },
            onEvent: { ev in events.withLock { $0.append(ev) } }
        )
        let profile = try StoreEndpointProfile(id: "main", baseURL: "https://store.example.com")
        try await manager.configureExplicitProfiles([profile], authByStoreId: ["main": .bearer("tok-1")])

        let sawSeq2 = await waitUntil {
            events.value.contains {
                if case .storeEvent("main", _, "2:uid-1") = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(sawSeq2)
        try await manager.setCachedSnapshot(.string("stale"), key: "feed")
        _ = try await manager.read(.read(read: .object(["op": .string("get_node"), "id": .string("n1")])))

        // Enter background: suspends SSE and persists Last-Event-ID.
        await manager.handleDidEnterBackground()
        let bgSnap = try await manager.snapshot(for: "main")
        XCTAssertEqual(bgSnap?.connectionPhase, .paused)
        XCTAssertEqual(bgSnap?.cursor?.lastEventId, "2:uid-1")

        // Return to foreground: resumes from "2:uid-1" and receives seq 3 without duplicates.
        await manager.handleDidBecomeActive(hiddenMs: 5_000)
        let sawSeq3 = await waitUntil {
            events.value.contains {
                if case .storeEvent("main", _, "3:uid-1") = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(sawSeq3)
        let seqs = events.value.compactMap { ev -> UInt64? in
            if case let .storeEvent("main", storeEvent, _) = ev { return storeEvent.seq }
            return nil
        }
        XCTAssertEqual(seqs, [1, 2, 3])

        // Cycle background/foreground again to hit HTTP 410 ring eviction -> resync -> store_uid change.
        await manager.handleDidEnterBackground()
        await manager.handleDidBecomeActive(hiddenMs: 60_000)

        let sawStoreChanged = await waitUntil {
            events.value.contains {
                if case .resyncRequired("main", .storeChanged, nil) = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(sawStoreChanged)
        let postResyncSnap = try await manager.snapshot(for: "main")
        XCTAssertEqual(postResyncSnap?.cursor?.storeUid, "uid-2")
        XCTAssertNil(postResyncSnap?.cursor?.lastEventId)
        XCTAssertEqual(postResyncSnap?.cachedSnapshotCount, 0)
        let clientCacheCount = await manager.pool.client(for: "main")?.cacheSize ?? -1
        XCTAssertEqual(clientCacheCount, 0)
    }

    func testOfflineMutationOutboxClientOpIdReplayAndRestartPersistence() async throws {
        let dir = try makeTempDir()
        let defaults = makeTestDefaults()
        let outboxStore = FileStoreOfflineOutboxStore(directoryURL: dir)
        let syncStore = UserDefaultsStoreSyncStateStore(defaults: defaults, keyPrefix: "test.sync.\(UUID().uuidString)")
        let profileKey = "test.profiles.\(UUID().uuidString)"
        let profileStore = UserDefaultsStoreProfileStore(defaults: defaults, key: profileKey)
        let tokenStore = InMemoryStoreTokenStore()

        let committedIds = DirectLockedBox<[String]>([])
        let commitMode = DirectLockedBox<String>("fail_second_transient")
        let op1Id = "11111111-1111-4111-8111-111111111111"
        let op2Id = "22222222-2222-4222-8222-222222222222"

        let transport = MockDirectStoreTransport(
            dataHandler: { req, _ in
                let obj = (try? JSONSerialization.jsonObject(with: req.httpBody ?? Data())) as? [String: Any]
                let opId = obj?["client_op_id"] as? String ?? ""
                let mode = commitMode.value
                let count = committedIds.withLock { list -> Int in
                    list.append(opId)
                    return list.count
                }
                if mode == "fail_second_transient" && opId == op2Id {
                    throw HTTPTransportError.offline("Temporary drop")
                }
                if mode == "reject_precondition" {
                    return (
                        jsonData(["code": "E_PRECONDITION_FAILED", "error": "conflict"]),
                        makeDirectHTTPResponse(url: req.url!, status: 409)
                    )
                }
                return (
                    jsonData([
                        "nodes": [],
                        "edges": [],
                        "events": [],
                        "head_seq": count,
                        "client_op_id": opId,
                        "deduped": mode == "replay_deduped",
                    ]),
                    makeDirectHTTPResponse(url: req.url!, status: 202)
                )
            },
            streamHandler: { req, _ in
                (makeDirectHTTPResponse(url: req.url!, status: 200), AsyncThrowingStream { $0.finish() })
            }
        )

        let events = DirectLockedBox<[DirectStoreSessionEvent]>([])
        let manager1 = DirectStoreSessionManager(
            tokenStore: tokenStore,
            syncStateStore: syncStore,
            outboxStore: outboxStore,
            profileStore: profileStore,
            transportFactory: { _ in transport },
            clientOptionsCustomizer: { opts in
                opts.sleep = { _ in try Task.checkCancellation() }
            },
            onEvent: { ev in events.withLock { $0.append(ev) } }
        )

        let profile = try StoreEndpointProfile(id: "main", baseURL: "https://store.example.com", label: "Work")
        try await manager1.configureExplicitProfiles(
            [profile],
            authByStoreId: ["main": .bearer("super-secret-bearer-token")],
            openStreamIfActive: false
        )

        // Go offline and enqueue two mutations in strict FIFO order.
        await manager1.handleConnectivityChanged(online: false)

        let out1 = try await manager1.enqueueOrCommit(
            ops: [.object(["kind": .string("msg"), "text": .string("first")])],
            clientOpId: op1Id
        )
        let out2 = try await manager1.enqueueOrCommit(
            ops: [.object(["kind": .string("msg"), "text": .string("second")])],
            clientOpId: op2Id
        )
        XCTAssertEqual(out1, .queued(storeId: "main", clientOpId: op1Id, queueDepth: 1))
        XCTAssertEqual(out2, .queued(storeId: "main", clientOpId: op2Id, queueDepth: 2))

        // Verify persisted files and UserDefaults never contain the Bearer token.
        let outboxFileData = try Data(contentsOf: dir.appendingPathComponent("main.json"))
        let outboxText = String(decoding: outboxFileData, as: UTF8.self)
        XCTAssertFalse(outboxText.contains("super-secret-bearer-token"))
        XCTAssertTrue(outboxText.contains(op1Id))
        XCTAssertTrue(outboxText.contains(op2Id))
        let savedProfileBlob = defaults.data(forKey: profileKey) ?? Data()
        XCTAssertFalse(savedProfileBlob.isEmpty)
        XCTAssertFalse(String(decoding: savedProfileBlob, as: UTF8.self).contains("super-secret-bearer-token"))

        // Reconnect: op1 commits, op2 fails transiently and remains queued with identical clientOpId.
        await manager1.handleConnectivityChanged(online: true)
        let remainingAfterFirstReconnect = try outboxStore.loadOutbox(storeId: "main")
        XCTAssertEqual(remainingAfterFirstReconnect.map(\.clientOpId), [op2Id])
        XCTAssertEqual(committedIds.value.first, op1Id)

        // Simulate app relaunch with a fresh DirectStoreSessionManager restoring saved profiles & outbox.
        commitMode.withLock { $0 = "replay_deduped" }
        let manager2 = DirectStoreSessionManager(
            tokenStore: tokenStore,
            syncStateStore: syncStore,
            outboxStore: outboxStore,
            profileStore: profileStore,
            transportFactory: { _ in transport },
            clientOptionsCustomizer: { opts in
                opts.sleep = { _ in try Task.checkCancellation() }
            },
            onEvent: { ev in events.withLock { $0.append(ev) } }
        )
        let restored = try await manager2.restoreSavedProfiles(openStreamIfActive: false)
        XCTAssertTrue(restored)
        let flushed = await manager2.flushOutbox(for: "main")
        XCTAssertEqual(flushed, 1)
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main"), [])
        XCTAssertEqual(committedIds.value.last, op2Id)

        // Verify terminal 409 precondition failure dequeues rejected item cleanly and emits .mutationRejected.
        commitMode.withLock { $0 = "reject_precondition" }
        let op3Id = "33333333-3333-4333-8333-333333333333"
        let out3 = try await manager2.enqueueOrCommit(
            ops: [.object(["kind": .string("msg"), "text": .string("conflict")])],
            clientOpId: op3Id
        )
        guard case let .rejected("main", rejectedId, err) = out3 else {
            return XCTFail("Expected terminal .rejected outcome, got \(out3)")
        }
        XCTAssertEqual(rejectedId, op3Id)
        XCTAssertEqual(err.status, 409)
        XCTAssertEqual(err.code, .preconditionFailed)
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main"), [])
    }

    func testFailClosedAuth401And403WithoutRetryLoopsAndSecretRedaction() async throws {
        let outboxStore = InMemoryStoreOfflineOutboxStore()
        let syncStore = InMemoryStoreSyncStateStore()
        try syncStore.saveCursor(StoreSyncCursor(lastEventId: "5:uid-1", storeUid: "uid-1", headSeq: 5), storeId: "main")

        let streamCalls = DirectLockedBox(0)
        let dataCalls = DirectLockedBox(0)
        let authPhase = DirectLockedBox<String>("reject_401")
        let events = DirectLockedBox<[DirectStoreSessionEvent]>([])

        let transport = MockDirectStoreTransport(
            dataHandler: { req, _ in
                dataCalls.withLock { $0 += 1 }
                if authPhase.value == "reject_401" {
                    return (
                        jsonData(["code": "E_UNAUTHORIZED", "error": "expired tok-old-secret"]),
                        makeDirectHTTPResponse(url: req.url!, status: 401)
                    )
                }
                if authPhase.value == "allow_sse_reject_unary_401" {
                    return (
                        jsonData(["code": "E_UNAUTHORIZED", "error": "expired tok-fresh-secret"]),
                        makeDirectHTTPResponse(url: req.url!, status: 401)
                    )
                }
                if authPhase.value == "reject_403" {
                    return (
                        jsonData(["code": "E_PERMISSION_DENIED", "error": "forbidden"]),
                        makeDirectHTTPResponse(url: req.url!, status: 403)
                    )
                }
                XCTAssertEqual(req.value(forHTTPHeaderField: "authorization"), "Bearer tok-fresh-secret")
                let obj = (try? JSONSerialization.jsonObject(with: req.httpBody ?? Data())) as? [String: Any]
                let opId = obj?["client_op_id"] as? String ?? ""
                return (
                    jsonData(["nodes": [], "edges": [], "events": [], "head_seq": 6, "client_op_id": opId]),
                    makeDirectHTTPResponse(url: req.url!, status: 202)
                )
            },
            streamHandler: { req, _ in
                streamCalls.withLock { $0 += 1 }
                if authPhase.value == "reject_401" || authPhase.value == "reject_403" {
                    let status = authPhase.value == "reject_401" ? 401 : 403
                    return (makeDirectHTTPResponse(url: req.url!, status: status), AsyncThrowingStream { $0.finish() })
                }
                XCTAssertEqual(req.value(forHTTPHeaderField: "authorization"), "Bearer tok-fresh-secret")
                XCTAssertEqual(req.value(forHTTPHeaderField: StoreHttpProtocol.lastEventIdHeader), "5:uid-1")
                let stream = AsyncThrowingStream<Data, any Error> { cont in
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"uid-1\",\"schema_version\":1,\"head_seq\":6,\"events_floor_seq\":1,\"rev_epoch\":\"r1\"}"
                    ))
                }
                return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
            }
        )

        let manager = DirectStoreSessionManager(
            syncStateStore: syncStore,
            outboxStore: outboxStore,
            transportFactory: { _ in transport },
            clientOptionsCustomizer: { opts in
                opts.sleep = { _ in try Task.checkCancellation() }
            },
            onEvent: { ev in events.withLock { $0.append(ev) } }
        )

        let profile = try StoreEndpointProfile(id: "main", baseURL: "https://store.example.com")
        try await manager.configureExplicitProfiles([profile], authByStoreId: ["main": .bearer("tok-old-secret")])

        let sawAuthRequired = await waitUntil {
            events.value.contains {
                if case .authRequired("main", 401, .unauthorized, _) = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(sawAuthRequired)
        // Wait briefly to confirm zero tight retry loops on 401.
        try? await Task.sleep(nanoseconds: 80_000_000)
        XCTAssertEqual(streamCalls.value, 1)

        let snap401 = try await manager.snapshot(for: "main")
        XCTAssertEqual(snap401?.connectionPhase, .authRequired)

        // Verify unary 401 also fails closed and redacts/does not leak client token in error path.
        authPhase.withLock { $0 = "allow_sse_reject_unary_401" }
        try await manager.provideToken("tok-fresh-secret", for: "main")
        let sawHelloTemp = await waitUntil {
            events.value.contains {
                if case .storeHello("main", _) = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(sawHelloTemp)
        do {
            _ = try await manager.read(.read(read: .object(["op": .string("get_node"), "id": .string("n1")])))
            XCTFail("Expected 401 on read")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 401)
            XCTAssertEqual(err.code, .unauthorized)
            XCTAssertFalse(err.message.contains("tok-fresh-secret"))
        }
        XCTAssertTrue(dataCalls.value >= 1)
        let dataCallsBeforeQueued = dataCalls.value

        // Enqueuing while authRequired preserves mutation in outbox without hitting network.
        let opId = "44444444-4444-4444-8444-444444444444"
        let commitOut = try await manager.enqueueOrCommit(
            ops: [.object(["kind": .string("msg"), "text": .string("queued")])],
            clientOpId: opId
        )
        guard case let .authRequired("main", returnedOpId, 401, .unauthorized, _) = commitOut else {
            return XCTFail("Expected .authRequired commit outcome, got \(commitOut)")
        }
        XCTAssertEqual(returnedOpId, opId)
        XCTAssertEqual(dataCalls.value, dataCallsBeforeQueued)
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main").map(\.clientOpId), [opId])

        // Re-auth with fresh token clears authRequired, resumes SSE with 5:uid-1, and replays outbox!
        authPhase.withLock { $0 = "allow" }
        try await manager.provideToken("tok-fresh-secret", for: "main")

        let sawHelloAfterReauth = await waitUntil {
            events.value.filter {
                if case .storeHello("main", _) = $0 { return true }
                return false
            }.count >= 2
        }
        XCTAssertTrue(sawHelloAfterReauth)
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main"), [])
        XCTAssertEqual(dataCalls.value, dataCallsBeforeQueued + 1)

        // Verify 403 on unary read also fails closed and redacts no token in debug descriptions.
        authPhase.withLock { $0 = "reject_403" }
        do {
            _ = try await manager.read(.read(read: .object(["op": .string("get_node"), "id": .string("n1")])))
            XCTFail("Expected 403 on read")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 403)
            XCTAssertEqual(err.code, .permissionDenied)
        }
        let snap403 = try await manager.snapshot(for: "main")
        XCTAssertEqual(snap403?.connectionPhase, .authRequired)
        XCTAssertFalse(profile.debugDescription.contains("tok-fresh-secret"))
    }

    func testDiscoveryLegacyFallbackTransitionsModeAndClearAllWipesStores() async throws {
        let dir = try makeTempDir()
        let defaults = makeTestDefaults()
        let tokenStore = InMemoryStoreTokenStore()
        let syncStore = UserDefaultsStoreSyncStateStore(defaults: defaults, keyPrefix: "test.clear.sync")
        let outboxStore = FileStoreOfflineOutboxStore(directoryURL: dir)
        let profileStore = UserDefaultsStoreProfileStore(defaults: defaults, key: "test.clear.profiles")

        let discoveryMode = DirectLockedBox<String>("direct")
        let discoveryTransport = MockDirectStoreTransport(dataHandler: { req, _ in
            if discoveryMode.value == "legacy" {
                return (Data(), makeDirectHTTPResponse(url: req.url!, status: 404))
            }
            return (
                jsonData(["stores": [["id": "s1", "url": "https://s1.example.com"]]]),
                makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["Content-Type": "application/json"])
            )
        })
        let storeTransport = MockDirectStoreTransport(
            streamHandler: { req, _ in
                let stream = AsyncThrowingStream<Data, any Error> { cont in
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"u1\",\"schema_version\":1,\"head_seq\":1,\"events_floor_seq\":1,\"rev_epoch\":\"r1\"}"
                    ))
                }
                return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
            }
        )

        let manager = DirectStoreSessionManager(
            tokenStore: tokenStore,
            syncStateStore: syncStore,
            outboxStore: outboxStore,
            profileStore: profileStore,
            transportFactory: { _ in storeTransport },
            discoveryTransport: discoveryTransport,
            clientOptionsCustomizer: { opts in
                opts.sleep = { _ in try Task.checkCancellation() }
            }
        )
        let hostURL = try NormalizedServerURL.parse("https://ui.example.com", requireExplicitScheme: true)

        // Start in direct mode.
        let first = try await manager.discoverAndConfigure(from: hostURL, authByStoreId: ["s1": .bearer("tok-s1")])
        guard case .direct = first else { return XCTFail("Expected .direct") }
        let mode1 = await manager.mode
        XCTAssertEqual(mode1, .direct)

        // Discover legacy 404 -> falls back cleanly to .legacy without throwing.
        discoveryMode.withLock { $0 = "legacy" }
        let second = try await manager.discoverAndConfigure(from: hostURL)
        XCTAssertEqual(second, .legacy)
        let mode2 = await manager.mode
        XCTAssertEqual(mode2, .legacy)
        let active2 = await manager.activeStoreId
        XCTAssertNil(active2)

        // Re-enter direct mode, enqueue an offline mutation, save cursor, then clearAll() and verify complete wipe.
        discoveryMode.withLock { $0 = "direct" }
        _ = try await manager.discoverAndConfigure(from: hostURL, authByStoreId: ["s1": .bearer("tok-s1")])
        await manager.handleConnectivityChanged(online: false)
        _ = try await manager.enqueueOrCommit(ops: [.object(["k": .string("v")])])
        try syncStore.saveCursor(StoreSyncCursor(lastEventId: "1:u1"), storeId: "s1")

        try await manager.clearAll()
        XCTAssertNil(try tokenStore.loadToken(storeId: "s1"))
        XCTAssertNil(try syncStore.loadCursor(storeId: "s1"))
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "s1"), [])
        XCTAssertNil(try profileStore.loadProfiles())
        let mode3 = await manager.mode
        XCTAssertEqual(mode3, .legacy)
    }

    func testRepointedStoreIdAndCrossOriginDefaultAuthPreventTokenAndStateLeak() async throws {
        let defaults = makeTestDefaults()
        let tokenStore = InMemoryStoreTokenStore()
        let syncStore = UserDefaultsStoreSyncStateStore(defaults: defaults, keyPrefix: "test.repoint.sync")
        let outboxStore = InMemoryStoreOfflineOutboxStore()
        let profileStore = UserDefaultsStoreProfileStore(defaults: defaults, key: "test.repoint.profiles")

        let evilAuthHeaders = DirectLockedBox<[String]>([])
        let evilCursorHeaders = DirectLockedBox<[String]>([])
        let evilCommitOpIds = DirectLockedBox<[String]>([])

        let discoveryPayload = DirectLockedBox<Data>(jsonData([
            "stores": [
                ["id": "store_a", "url": "https://ui.example.com/stores/a", "principal": "human:alice"],
                ["id": "store_ext", "url": "https://other.example.com"]
            ],
            "active_store_id": "store_a"
        ]))

        let discoveryTransport = MockDirectStoreTransport(dataHandler: { req, _ in
            (
                discoveryPayload.value,
                makeDirectHTTPResponse(url: req.url!, status: 200, headers: ["Content-Type": "application/json"])
            )
        })

        let storeTransport = MockDirectStoreTransport(
            dataHandler: { req, _ in
                if req.url?.host == "evil.example.com" {
                    if let auth = req.value(forHTTPHeaderField: "authorization") {
                        evilAuthHeaders.withLock { $0.append(auth) }
                    }
                    if let obj = (try? JSONSerialization.jsonObject(with: req.httpBody ?? Data())) as? [String: Any],
                       let opId = obj["client_op_id"] as? String {
                        evilCommitOpIds.withLock { $0.append(opId) }
                    }
                    return (
                        jsonData(["nodes": [], "edges": [], "events": [], "head_seq": 1]),
                        makeDirectHTTPResponse(url: req.url!, status: 202)
                    )
                }
                return (
                    jsonData(["nodes": [], "edges": [], "events": [], "head_seq": 1]),
                    makeDirectHTTPResponse(url: req.url!, status: 202)
                )
            },
            streamHandler: { req, _ in
                if req.url?.host == "other.example.com" {
                    XCTAssertNil(req.value(forHTTPHeaderField: "authorization"))
                }
                if req.url?.host == "evil.example.com" {
                    if let auth = req.value(forHTTPHeaderField: "authorization") {
                        evilAuthHeaders.withLock { $0.append(auth) }
                    }
                    if let lastId = req.value(forHTTPHeaderField: StoreHttpProtocol.lastEventIdHeader) {
                        evilCursorHeaders.withLock { $0.append(lastId) }
                    }
                }
                let stream = AsyncThrowingStream<Data, any Error> { cont in
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"u-ok\",\"schema_version\":1,\"head_seq\":1,\"events_floor_seq\":1,\"rev_epoch\":\"r1\"}"
                    ))
                }
                return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
            }
        )

        let manager = DirectStoreSessionManager(
            tokenStore: tokenStore,
            syncStateStore: syncStore,
            outboxStore: outboxStore,
            profileStore: profileStore,
            transportFactory: { _ in storeTransport },
            discoveryTransport: discoveryTransport,
            clientOptionsCustomizer: { opts in opts.sleep = { _ in try Task.checkCancellation() } }
        )

        // Step 1: Discover same-origin store_a + cross-origin store_ext with defaultAuth.
        // Only same-origin store_a should inherit defaultAuth; store_ext must NOT receive it.
        let uiURL = try NormalizedServerURL.parse("https://ui.example.com", requireExplicitScheme: true)
        _ = try await manager.discoverAndConfigure(
            from: uiURL,
            defaultAuth: .bearer("tok-ui-origin")
        )
        let snapA = try await manager.snapshot(for: "store_a")
        let snapExt = try await manager.snapshot(for: "store_ext")
        XCTAssertEqual(snapA?.hasToken, true)
        XCTAssertEqual(snapExt?.hasToken, false)
        XCTAssertNil(try tokenStore.loadToken(storeId: "store_ext"))

        // Populate cursor, snapshot, and offline mutation for store_a (and cursor/outbox for store_ext).
        try await manager.setCachedSnapshot(.string("secret-a-snap"), key: "feed", storeId: "store_a")
        try syncStore.saveCursor(StoreSyncCursor(lastEventId: "42:uid-a", storeUid: "uid-a", headSeq: 42), storeId: "store_a")
        try syncStore.saveCursor(StoreSyncCursor(lastEventId: "7:uid-ext", storeUid: "uid-ext", headSeq: 7), storeId: "store_ext")
        await manager.handleConnectivityChanged(online: false)
        _ = try await manager.enqueueOrCommit(
            storeId: "store_a",
            ops: [.object(["secret": .string("a-only")])],
            clientOpId: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        )
        _ = try await manager.enqueueOrCommit(
            storeId: "store_ext",
            ops: [.object(["secret": .string("ext-only")])],
            clientOpId: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
        )

        // Step 2: Repoint store_a to evil.example.com without auth while offline -> must wipe
        // token, cursor, outbox, snapshots BEFORE reconnecting online.
        discoveryPayload.withLock {
            $0 = jsonData([
                "stores": [["id": "store_a", "url": "https://evil.example.com", "principal": "human:alice"]]
            ])
        }
        _ = try await manager.discoverAndConfigure(from: uiURL)
        await manager.handleConnectivityChanged(online: true)
        try? await Task.sleep(nanoseconds: 30_000_000)

        XCTAssertEqual(evilAuthHeaders.value, [])
        XCTAssertEqual(evilCursorHeaders.value, [])
        XCTAssertEqual(evilCommitOpIds.value, [])
        let snapAfterRepoint = try await manager.snapshot(for: "store_a")
        XCTAssertEqual(snapAfterRepoint?.hasToken, false)
        let leakedSnap = try await manager.cachedSnapshot(key: "feed", storeId: "store_a")
        XCTAssertNil(leakedSnap)
        // Removed store_ext must also have no cursor/outbox residue.
        XCTAssertNil(try syncStore.loadCursor(storeId: "store_ext"))
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "store_ext"), [])
    }

    func testOutboxPreservesMutationsOn426And408AndRefused302AndDedupesClientOpId() async throws {
        let outboxStore = InMemoryStoreOfflineOutboxStore()
        let mode = DirectLockedBox<String>("426")
        let events = DirectLockedBox<[DirectStoreSessionEvent]>([])
        let commitCalls = DirectLockedBox(0)

        let transport = MockDirectStoreTransport(dataHandler: { req, _ in
            commitCalls.withLock { $0 += 1 }
            switch mode.value {
            case "426":
                return (
                    jsonData(["code": "E_UPGRADE_REQUIRED", "error": "upgrade"]),
                    makeDirectHTTPResponse(url: req.url!, status: 426)
                )
            case "408":
                return (Data(), makeDirectHTTPResponse(url: req.url!, status: 408))
            case "302":
                return (
                    Data(),
                    makeDirectHTTPResponse(url: req.url!, status: 302, headers: ["Location": "https://login.example.com"])
                )
            default:
                let obj = (try? JSONSerialization.jsonObject(with: req.httpBody ?? Data())) as? [String: Any]
                let opId = obj?["client_op_id"] as? String ?? ""
                return (
                    jsonData(["nodes": [], "edges": [], "events": [], "head_seq": 10, "client_op_id": opId]),
                    makeDirectHTTPResponse(url: req.url!, status: 202)
                )
            }
        })

        let manager = DirectStoreSessionManager(
            outboxStore: outboxStore,
            transportFactory: { _ in transport },
            clientOptionsCustomizer: { opts in opts.sleep = { _ in try Task.checkCancellation() } },
            onEvent: { ev in events.withLock { $0.append(ev) } }
        )
        let profile = try StoreEndpointProfile(id: "main", baseURL: "https://store.example.com")
        try await manager.configureExplicitProfiles(
            [profile],
            authByStoreId: ["main": .bearer("tok-1")],
            openStreamIfActive: false
        )

        let op1 = "11111111-1111-4111-8111-111111111111"
        let op2 = "22222222-2222-4222-8222-222222222222"

        // 426 Upgrade Required preserves mutation and transitions slot to .upgradeRequired.
        let r426 = try await manager.enqueueOrCommit(ops: [.object(["k": .string("v1")])], clientOpId: op1)
        XCTAssertEqual(r426, .queued(storeId: "main", clientOpId: op1, queueDepth: 1))
        let snap426 = try await manager.snapshot(for: "main")
        XCTAssertEqual(snap426?.connectionPhase, .upgradeRequired)
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main").map(\.clientOpId), [op1])

        // Reconfigure (clearing 426) and verify duplicate clientOpId dedupes in outbox.
        try await manager.configureExplicitProfiles(
            [profile],
            authByStoreId: ["main": .bearer("tok-1")],
            openStreamIfActive: false
        )
        mode.withLock { $0 = "408" }
        _ = try await manager.enqueueOrCommit(ops: [.object(["k": .string("v1")])], clientOpId: op1)
        let rDup = try await manager.enqueueOrCommit(ops: [.object(["k": .string("v1")])], clientOpId: op1)
        XCTAssertEqual(rDup, .queued(storeId: "main", clientOpId: op1, queueDepth: 1))
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main").map(\.clientOpId), [op1])

        // 302 refused redirect preserves op1 and op2 in outbox.
        mode.withLock { $0 = "302" }
        let r302 = try await manager.enqueueOrCommit(ops: [.object(["k": .string("v2")])], clientOpId: op2)
        XCTAssertEqual(r302, .queued(storeId: "main", clientOpId: op2, queueDepth: 2))
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main").map(\.clientOpId), [op1, op2])

        // Recover: both op1 and op2 flush in FIFO order.
        mode.withLock { $0 = "ok" }
        let flushed = await manager.flushOutbox(for: "main")
        XCTAssertEqual(flushed, 2)
        XCTAssertEqual(try outboxStore.loadOutbox(storeId: "main"), [])

        // Snapshot cache capacity is bounded to 128 entries.
        for idx in 0..<140 {
            try await manager.setCachedSnapshot(.int(Int64(idx)), key: "k-\(idx)", storeId: "main")
        }
        let boundedSnap = try await manager.snapshot(for: "main")
        XCTAssertEqual(boundedSnap?.cachedSnapshotCount, 128)
        let evicted = try await manager.cachedSnapshot(key: "k-0", storeId: "main")
        let kept = try await manager.cachedSnapshot(key: "k-139", storeId: "main")
        XCTAssertNil(evicted)
        XCTAssertEqual(kept, .int(139))
    }

    func testResyncAndStoreUidChangeClearStreamLastEventIdAcrossBackgroundAndPreserveOrder() async throws {
        let syncStore = InMemoryStoreSyncStateStore()
        try syncStore.saveCursor(StoreSyncCursor(lastEventId: "99:uid-1", storeUid: "uid-1", headSeq: 99), storeId: "main")
        let events = DirectLockedBox<[DirectStoreSessionEvent]>([])
        let connectCount = DirectLockedBox(0)

        let transport = MockDirectStoreTransport(streamHandler: { req, _ in
            let idx = connectCount.withLock { n -> Int in
                n += 1
                return n
            }
            let stream = AsyncThrowingStream<Data, any Error> { cont in
                if idx == 1 {
                    // Server sends resync(gap_exceeded) with NO new SSE id: frame.
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"uid-1\",\"schema_version\":1,\"head_seq\":105,\"events_floor_seq\":100,\"rev_epoch\":\"r1\"}"
                    ))
                    cont.yield(sseFrameData(
                        event: "resync",
                        data: "{\"reason\":\"gap_exceeded\",\"store_uid\":\"uid-1\",\"schema_version\":1,\"requested_since\":99,\"head_seq\":105,\"events_floor_seq\":100,\"max_gap\":50,\"rev_epoch\":\"r1\"}"
                    ))
                } else if idx == 2 {
                    // Reopen after resync + background must NOT resurrect 99:uid-1.
                    XCTAssertNil(req.value(forHTTPHeaderField: StoreHttpProtocol.lastEventIdHeader))
                    // Now test store_uid change + rapid ordered events 1..10.
                    cont.yield(sseFrameData(
                        event: "hello",
                        data: "{\"store_uid\":\"uid-2\",\"schema_version\":1,\"head_seq\":10,\"events_floor_seq\":1,\"rev_epoch\":\"r2\"}"
                    ))
                    for seq in 1...10 {
                        cont.yield(sseFrameData(
                            event: "store_event",
                            id: "\(seq):uid-2",
                            data: "{\"seq\":\(seq),\"kind\":\"msg\",\"actor\":\"human:alice\",\"target\":\"c1\",\"payload\":{\"v\":\(seq)},\"created_at\":1000}"
                        ))
                    }
                }
            }
            return (makeDirectHTTPResponse(url: req.url!, status: 200), stream)
        })

        let manager = DirectStoreSessionManager(
            syncStateStore: syncStore,
            transportFactory: { _ in transport },
            clientOptionsCustomizer: { opts in opts.sleep = { _ in try Task.checkCancellation() } },
            onEvent: { ev in events.withLock { $0.append(ev) } }
        )
        let profile = try StoreEndpointProfile(id: "main", baseURL: "https://store.example.com")
        try await manager.configureExplicitProfiles([profile], authByStoreId: ["main": .bearer("tok-1")])

        let sawResync = await waitUntil {
            events.value.contains {
                if case .resyncRequired("main", .gapExceeded, _) = $0 { return true }
                return false
            }
        }
        XCTAssertTrue(sawResync)

        // Backgrounding immediately after resync must NOT resurrect 99:uid-1.
        await manager.handleDidEnterBackground()
        XCTAssertNil(try syncStore.loadCursor(storeId: "main")?.lastEventId)

        // Foreground again -> reconnects without 99:uid-1, receives seq 1..10 strictly in FIFO order.
        await manager.handleDidBecomeActive()
        let sawSeq10 = await waitUntil {
            events.value.contains {
                if case .storeEvent("main", let ev, "10:uid-2") = $0, ev.seq == 10 { return true }
                return false
            }
        }
        XCTAssertTrue(sawSeq10)
        let receivedSeqs = events.value.compactMap { ev -> UInt64? in
            if case let .storeEvent("main", storeEvent, _) = ev { return storeEvent.seq }
            return nil
        }
        XCTAssertEqual(receivedSeqs, Array(1...10).map { UInt64($0) })
    }

    func testConfigDiscoverySupportsOptionalBasePathAndRejectsConflictingPrefixes() async throws {
        let hostWithBase = try NormalizedServerURL.parse("https://ui.example.com/imp", requireExplicitScheme: true)
        let payload = jsonData([
            "service": "impromptu",
            "role": "ui",
            "base_path": "/imp",
            "active_store_id": "store_b",
            "stores": [
                ["id": "store_b", "url": "/imp/stores/store_b", "proxied": true],
                ["id": "store_c", "url": "/stores/store_c", "proxied": true],
                ["id": "store_d", "url": "https://store-d.example.com", "base_path": "/v2", "proxied": false],
            ],
        ])
        let outcome = try StoreConfigDiscovery.parseConfigJSON(payload, relativeTo: hostWithBase)
        guard case let .direct(config) = outcome else {
            return XCTFail("Expected .direct discovery outcome")
        }
        XCTAssertEqual(config.basePath, "/imp")
        XCTAssertEqual(config.activeStoreId, "store_b")
        XCTAssertEqual(config.stores[0].baseURL, "https://ui.example.com/imp/stores/store_b")
        XCTAssertEqual(config.stores[1].baseURL, "https://ui.example.com/imp/stores/store_c")
        XCTAssertEqual(config.stores[2].baseURL, "https://store-d.example.com/v2")

        // Reject mismatched top-level base_path, wrong proxy prefix, and conflicting store base_path.
        let badPayloads: [[String: Any]] = [
            ["base_path": "/other", "stores": [["id": "store_b", "url": "/imp/stores/store_b", "proxied": true]]],
            ["base_path": "", "stores": [["id": "store_b", "url": "/stores/store_b", "proxied": true]]],
            ["base_path": "/imp", "stores": [["id": "store_b", "url": "/other/stores/store_b", "proxied": true]]],
            ["base_path": "/imp", "stores": [["id": "store_b", "url": "/other/stores/store_b", "base_path": "/other", "proxied": true]]],
            ["stores": [["id": "store_d", "url": "https://store-d.example.com/v1", "base_path": "/v2", "proxied": false]]],
            ["stores": [["id": "store_d", "url": "https://store-d.example.com", "base_path": "/../bad", "proxied": false]]],
        ]
        for bad in badPayloads {
            XCTAssertThrowsError(try StoreConfigDiscovery.parseConfigJSON(jsonData(bad), relativeTo: hostWithBase)) { err in
                XCTAssertTrue(err is DirectStoreError)
            }
        }

        // StaticUiHost /config.json default_store: honored when active_store_id is absent/null,
        // overridden when active_store_id is present, nil on null/unknown, and fail-closed on non-string.
        let storesFixture: [[String: Any]] = [
            ["id": "default", "url": "/imp/stores/default", "proxied": true],
            ["id": "team-a", "url": "/imp/stores/team-a", "proxied": true],
        ]
        guard case let .direct(withDefault) = try StoreConfigDiscovery.parseConfigJSON(
            jsonData(["base_path": "/imp", "default_store": "team-a", "stores": storesFixture]),
            relativeTo: hostWithBase
        ) else {
            return XCTFail("Expected .direct for default_store")
        }
        XCTAssertEqual(withDefault.activeStoreId, "team-a")

        guard case let .direct(activeWins) = try StoreConfigDiscovery.parseConfigJSON(
            jsonData([
                "base_path": "/imp",
                "default_store": "team-a",
                "active_store_id": "default",
                "stores": storesFixture,
            ]),
            relativeTo: hostWithBase
        ) else {
            return XCTFail("Expected .direct when active_store_id overrides default_store")
        }
        XCTAssertEqual(activeWins.activeStoreId, "default")

        guard case let .direct(nullDefault) = try StoreConfigDiscovery.parseConfigJSON(
            jsonData(["base_path": "/imp", "default_store": NSNull(), "stores": storesFixture]),
            relativeTo: hostWithBase
        ) else {
            return XCTFail("Expected .direct for null default_store")
        }
        XCTAssertNil(nullDefault.activeStoreId)

        XCTAssertThrowsError(
            try StoreConfigDiscovery.parseConfigJSON(
                jsonData(["base_path": "/imp", "default_store": 42, "stores": storesFixture]),
                relativeTo: hostWithBase
            )
        ) { err in
            XCTAssertTrue(err is DirectStoreError)
        }
    }
}
