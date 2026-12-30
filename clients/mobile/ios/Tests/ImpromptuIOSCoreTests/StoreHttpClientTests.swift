import Foundation
import XCTest
@testable import ImpromptuIOSCore

private final class LockedBox<Value>: @unchecked Sendable {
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

private final class MockStoreTransport: StoreHttpTransport, @unchecked Sendable {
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
            (Data(), makeHTTPResponse(url: req.url!, status: 500))
        },
        streamHandler: @escaping StreamHandler = { req, _ in
            (makeHTTPResponse(url: req.url!, status: 500), AsyncThrowingStream { $0.finish() })
        }
    ) {
        self.dataHandler = dataHandler
        self.streamHandler = streamHandler
    }

    var dataRequests: [URLRequest] { lock.withLock { recordedDataRequests } }
    var streamRequests: [URLRequest] { lock.withLock { recordedStreamRequests } }
    var totalRequestCount: Int { lock.withLock { recordedDataRequests.count + recordedStreamRequests.count } }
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

private final class FailingDeleteTokenStore: StoreTokenStore, @unchecked Sendable {
    let inner = InMemoryStoreTokenStore()
    let failDeletes = LockedBox(false)

    func loadToken(storeId: String) throws -> String? {
        try inner.loadToken(storeId: storeId)
    }

    func saveToken(_ token: String, storeId: String) throws {
        try inner.saveToken(token, storeId: storeId)
    }

    func deleteToken(storeId: String) throws {
        if failDeletes.value {
            throw StoreClientError.keychainStatus(-25308)
        }
        try inner.deleteToken(storeId: storeId)
    }

    func deleteAllTokens() throws {
        if failDeletes.value {
            throw StoreClientError.keychainStatus(-25308)
        }
        try inner.deleteAllTokens()
    }
}

private final class StubStoreURLProtocol: URLProtocol, @unchecked Sendable {
    typealias Handler = @Sendable (URLRequest, StubStoreURLProtocol) -> Void

    private static let handlers = LockedBox<[String: Handler]>([:])
    private let stopped = LockedBox(false)

    static func register(host: String, handler: @escaping Handler) {
        handlers.withLock { $0[host] = handler }
    }

    static func unregister(hosts: [String]) {
        handlers.withLock { map in
            for host in hosts { map.removeValue(forKey: host) }
        }
    }

    var isStopped: Bool { stopped.value }

    override class func canInit(with request: URLRequest) -> Bool {
        guard let host = request.url?.host else { return false }
        return handlers.withLock { $0[host] != nil }
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest {
        request
    }

    override func startLoading() {
        guard let host = request.url?.host,
              let handler = Self.handlers.withLock({ $0[host] }) else {
            client?.urlProtocol(self, didFailWithError: URLError(.badURL))
            return
        }
        handler(request, self)
    }

    override func stopLoading() {
        stopped.withLock { $0 = true }
    }
}

private func makeHTTPResponse(
    url: URL,
    status: Int,
    headers: [String: String] = [:]
) -> HTTPURLResponse {
    HTTPURLResponse(url: url, statusCode: status, httpVersion: "HTTP/1.1", headerFields: headers)!
}

private func makeChunkStream(_ chunks: [Data], trailingError: (any Error)? = nil) -> AsyncThrowingStream<Data, any Error> {
    AsyncThrowingStream { continuation in
        for chunk in chunks {
            continuation.yield(chunk)
        }
        if let trailingError {
            continuation.finish(throwing: trailingError)
        } else {
            continuation.finish()
        }
    }
}

private func jsonObject(_ data: Data) throws -> [String: Any] {
    try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
}

private func waitUntil(
    timeoutSeconds: TimeInterval = 3.0,
    _ message: String,
    condition: @Sendable () -> Bool
) async throws {
    let deadline = Date().addingTimeInterval(timeoutSeconds)
    while !condition() {
        if Date() >= deadline {
            XCTFail("Timed out waiting for: \(message)")
            throw CancellationError()
        }
        try await Task.sleep(nanoseconds: 5_000_000)
    }
}

private let sampleHelloV2JSON = """
{
  "service": "impromptu",
  "role": "store",
  "instance_id": "inst_0123456789abcdef01234567",
  "display_name": "Personal Store",
  "protocol_version": 2,
  "min_protocol_version": 1,
  "server_version": "0.9.0",
  "store_api_prefix": "/api/v1",
  "ui_version": "none",
  "asset_manifest_hash": "none",
  "schema_version": 7,
  "min_client_schema": 1,
  "base_path": "/stores/team-a",
  "auth_modes": ["bearer"],
  "capabilities": ["store.http_v1", "ops.dedupe_v1", "blobs.v1", "store.table_revs_v1"],
  "limits": { "max_blob_bytes": 2097152, "sse_max_gap": 2000 },
  "push": { "enabled": false, "modes": [], "webpush_vapid_pubkey": null },
  "oidc": null
}
"""

private let sampleSSEHello = "event: hello\ndata: {\"store_uid\":\"uid-1\",\"schema_version\":7,\"head_seq\":10,\"events_floor_seq\":1,\"rev_epoch\":\"ep-1\"}\n\n"
private let sampleDigest = String(repeating: "a1b2c3d4", count: 8)

final class StoreHttpClientTests: XCTestCase {
    // MARK: - Wire Parity & Encoding

    func testErrorCodesResyncReasonsAndRedactionParity() async throws {
        let expectedCodes = [
            "E_UNAUTHORIZED",
            "E_PERMISSION_DENIED",
            "E_VETOED",
            "E_PRECONDITION_FAILED",
            "E_IDEMPOTENCY_MISMATCH",
            "E_OP_UNKNOWN",
            "E_VALIDATION",
            "E_NOT_FOUND",
            "E_PAYLOAD_TOO_LARGE",
            "E_UPGRADE_REQUIRED",
            "E_DEPTH_EXCEEDED",
            "E_NOT_IMPLEMENTED",
            "E_UNAVAILABLE",
            "E_INTERNAL",
        ]
        XCTAssertEqual(StoreErrorCode.allCases.count, 14)
        XCTAssertEqual(StoreErrorCode.allCases.map(\.rawValue), expectedCodes)
        for code in StoreErrorCode.allCases {
            let encoded = try JSONEncoder().encode(code)
            XCTAssertEqual(try JSONDecoder().decode(StoreErrorCode.self, from: encoded), code)
        }

        XCTAssertEqual(
            ResyncReason.allCases.map(\.rawValue),
            ["store_changed", "schema_changed", "cursor_ahead", "gap_exceeded", "acl_changed"]
        )
        XCTAssertTrue(ResyncReason.storeChanged.invalidatesETagCache)
        XCTAssertTrue(ResyncReason.schemaChanged.invalidatesETagCache)
        XCTAssertTrue(ResyncReason.aclChanged.invalidatesETagCache)
        XCTAssertFalse(ResyncReason.cursorAhead.invalidatesETagCache)
        XCTAssertFalse(ResyncReason.gapExceeded.invalidatesETagCache)

        XCTAssertEqual(CommitProvenance.allCases.map(\.rawValue), ["untrusted_data", "request", "directive"])
        XCTAssertEqual(CommitPrivilege.allCases.map(\.rawValue), ["none", "admin", "owner"])

        let secret = "tok_super_secret_98765"
        let auth = StoreAuth.bearer(secret)
        XCTAssertFalse(String(describing: auth).contains(secret))
        XCTAssertFalse(String(reflecting: auth).contains(secret))

        let transport = MockStoreTransport(dataHandler: { req, idx in
            if idx == 0 {
                let body = "{\"ok\":false,\"code\":\"E_VETOED\",\"error\":\"rejected \(secret)\",\"func\":\"guard_\(secret)\"}"
                return (Data(body.utf8), makeHTTPResponse(url: req.url!, status: 403, headers: ["x-imp-protocol-version": "2"]))
            }
            let body = "{\"ok\":false,\"code\":\"E_FUTURE_\(secret)\",\"error\":\"later\"}"
            return (Data(body.utf8), makeHTTPResponse(url: req.url!, status: 503))
        })
        let opts = try StoreHttpClientOptions(baseURL: "https://store.example.com", auth: auth, transport: transport)
        XCTAssertFalse(String(reflecting: opts).contains(secret))
        let client = try StoreHttpClient(options: opts)
        XCTAssertFalse(String(reflecting: client).contains(secret))
        XCTAssertTrue(client.hasToken)

        do {
            _ = try await client.read(.read(read: .object(["Node": .object(["id": .string("n1")])])))
            XCTFail("Expected E_VETOED")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 403)
            XCTAssertEqual(err.code, .vetoed)
            XCTAssertEqual(err.rawCode, "E_VETOED")
            XCTAssertEqual(err.serverVersion, 2)
            XCTAssertEqual(err.message, "rejected <redacted>")
            XCTAssertEqual(err.funcName, "guard_<redacted>")
            XCTAssertFalse(err.isUpgradeRequired)
        }

        do {
            _ = try await client.read(.read(read: .object(["Node": .object(["id": .string("n1")])])))
            XCTFail("Expected E_FUTURE_CODE")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 503)
            XCTAssertEqual(err.code, .unavailable)
            XCTAssertEqual(err.rawCode, "E_FUTURE_<redacted>")
            XCTAssertFalse(err.description.contains(secret))
        }
    }

    func testRequestEncodingIsDenyUnknownFieldsSafe() throws {
        let minCommit = try jsonObject(StoreWire.encode(CommitRequest(ops: [.object(["kind": .string("noop")])])))
        XCTAssertEqual(Set(minCommit.keys), ["ops"])

        let fullCommit = try jsonObject(StoreWire.encode(CommitRequest(
            ops: [.object(["k": .string("v")])],
            preconditions: [.object(["p": .int(1)])],
            caller: "human:alice",
            clientOpId: "op-1",
            requestHash: "h-1",
            delegatedTags: ["tag:a"],
            initiatingPrincipal: "human:alice",
            provenance: .directive,
            wakeToken: "w-1",
            callerPrivilege: CommitPrivilege.none
        )))
        XCTAssertEqual(Set(fullCommit.keys), [
            "caller", "preconditions", "ops", "client_op_id", "request_hash",
            "delegated_tags", "initiating_principal", "provenance", "wake_token", "caller_privilege",
        ])
        XCTAssertEqual(fullCommit["provenance"] as? String, "directive")
        XCTAssertEqual(fullCommit["caller_privilege"] as? String, "none")

        let tableRevs = try jsonObject(StoreWire.encode(TableRevsRequest(tables: ["a", "b"])))
        XCTAssertEqual(Set(tableRevs.keys), ["tables"])

        let readMin = try jsonObject(StoreWire.encode(ReadRequest.read(read: .object(["get": .string("n1")]))))
        XCTAssertEqual(Set(readMin.keys), ["op", "read"])
        XCTAssertEqual(readMin["op"] as? String, "read")

        let readFull = try jsonObject(StoreWire.encode(ReadRequest.read(
            read: .object(["get": .string("n1")]),
            options: ReadProjectionOpts(fields: ["/title"], maxBodyBytes: 512)
        )))
        XCTAssertEqual(Set(readFull.keys), ["op", "read", "fields", "max_body_bytes"])
        let readFullRaw = String(decoding: try StoreWire.encode(ReadProjectionOpts(fields: ["/title"])), as: UTF8.self)
        XCTAssertEqual(readFullRaw, "{\"fields\":[\"/title\"]}")

        let tryRead = try jsonObject(StoreWire.encode(ReadRequest.tryReadTable(
            spec: .object(["name": .string("t")]),
            read: .object(["all": .bool(true)])
        )))
        XCTAssertEqual(Set(tryRead.keys), ["op", "spec", "read"])
        XCTAssertEqual(tryRead["op"] as? String, "try_read_table")

        let readRevs = try jsonObject(StoreWire.encode(ReadTableRevsRequest(tables: ["t1"])))
        XCTAssertEqual(Set(readRevs.keys), ["op", "tables"])
        XCTAssertEqual(readRevs["op"] as? String, "table_revs")

        let taggedMin = try jsonObject(StoreWire.encode(QueryRequest.taggedPage(query: TaggedPageQuery(tag: "note"))))
        XCTAssertEqual(Set(taggedMin.keys), ["op", "query"])
        XCTAssertEqual(taggedMin["op"] as? String, "tagged_page")
        XCTAssertEqual(Set(try XCTUnwrap(taggedMin["query"] as? [String: Any]).keys), ["tag"])

        let taggedFull = try jsonObject(StoreWire.encode(TaggedPageQuery(
            tag: "note",
            requireTags: ["open"],
            exclusion: .object(["tags": .array([.string("archived")])]),
            excludeOutEdgeKinds: ["reply"],
            excludeOutEdgeToTagged: [.object(["kind": .string("ref")])],
            beforeTs: 1234,
            beforeId: "n9",
            limit: 50,
            includeOutEdges: true,
            includeTagEntries: true,
            incomingSummary: .object(["kinds": .array([])])
        )))
        XCTAssertEqual(Set(taggedFull.keys), [
            "tag", "require_tags", "exclusion", "exclude_out_edge_kinds",
            "exclude_out_edge_to_tagged", "before_ts", "before_id", "limit",
            "include_out_edges", "include_tag_entries", "incoming_summary",
        ])

        let treeMin = try jsonObject(StoreWire.encode(IncomingTreeQuery(rootId: "r1")))
        XCTAssertEqual(Set(treeMin.keys), ["root_id"])
        let treeFull = try jsonObject(StoreWire.encode(QueryRequest.incomingTree(
            query: IncomingTreeQuery(
                rootId: "r1",
                edgeKinds: ["reply"],
                exclusion: .object([:]),
                beforeTs: 99,
                beforeId: "e1",
                limit: 20,
                maxNodes: 200,
                includeTagEntries: true
            ),
            options: ReadProjectionOpts(fields: ["/body"], maxBodyBytes: 1024)
        )))
        XCTAssertEqual(Set(treeFull.keys), ["op", "query", "fields", "max_body_bytes"])
        XCTAssertEqual(treeFull["op"] as? String, "incoming_tree")
        XCTAssertEqual(Set(try XCTUnwrap(treeFull["query"] as? [String: Any]).keys), [
            "root_id", "edge_kinds", "exclusion", "before_ts", "before_id",
            "limit", "max_nodes", "include_tag_entries",
        ])

        let active = try jsonObject(StoreWire.encode(QueryRequest.activeNodesPage(afterId: "n1", limit: 10)))
        XCTAssertEqual(Set(active.keys), ["op", "after_id", "limit"])
        XCTAssertEqual(active["op"] as? String, "active_nodes_page")

        let wf = try jsonObject(StoreWire.encode(WatchFilter(
            includePrefixes: ["node."],
            excludePrefixes: ["tmp."],
            includeTags: ["a"],
            excludeTags: ["b"]
        )))
        XCTAssertEqual(Set(wf.keys), ["include_prefixes", "exclude_prefixes", "include_tags", "exclude_tags"])

        let sampleJSON: JSONValue = .object([
            "b": .bool(true),
            "constructor": .string("kept"),
            "d": .double(3.5),
            "i": .int(9_000_000_000_000),
            "n": .null,
            "a": .array([.int(0), .bool(false)]),
        ])
        let roundTripped = try StoreWire.decode(JSONValue.self, from: StoreWire.encode(sampleJSON))
        XCTAssertEqual(roundTripped, sampleJSON)
        XCTAssertThrowsError(try StoreWire.encode(JSONValue.double(.nan)))
        XCTAssertThrowsError(try StoreWire.encode(JSONValue.double(.infinity)))
    }

    func testBoundaryValidationRejectsInvalidInputs() async throws {
        for badURL in [
            "",
            "store.example.com",
            "ftp://store.example.com",
            "https://user:pass@store.example.com",
            "https://store.example.com?token=abc",
            "https://store.example.com#frag",
            "https://store.example.com/a/../b",
            "http://store.example.com",
            "http://box.tail.ts.net:7710",
            "http://100.64.0.5:7710",
        ] {
            XCTAssertThrowsError(try StoreHttpClientOptions(baseURL: badURL), "Expected rejection: \(badURL)")
        }
        XCTAssertEqual(try StoreHttpClientOptions(baseURL: "http://127.0.0.1:7710/").serverURL.baseURLString, "http://127.0.0.1:7710")
        XCTAssertEqual(try StoreHttpClientOptions(baseURL: "https://store.example.com/stores/team-a/").serverURL.baseURLString, "https://store.example.com/stores/team-a")

        for badToken in ["", "   ", "a b", "tok\r\nX: 1", "tok\0", "toké"] {
            let opts = try StoreHttpClientOptions(baseURL: "https://store.example.com", auth: .bearer(badToken))
            XCTAssertThrowsError(try StoreHttpClient(options: opts), "Expected bad token: \(badToken)")
        }
        for badPrincipal in ["", "store", "alice", "role:admin", "node:1", "human:", "agent:", "human:a b", "human:a\nb"] {
            let opts = try StoreHttpClientOptions(baseURL: "https://store.example.com", principal: badPrincipal)
            XCTAssertThrowsError(try StoreHttpClient(options: opts), "Expected bad principal: \(badPrincipal)")
        }
        XCTAssertNoThrow(try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("  valid-tok  "),
            principal: " human:alice "
        )))
        XCTAssertThrowsError(try StoreHttpClient(options: StoreHttpClientOptions(baseURL: "https://store.example.com", protocolVersion: 0)))
        XCTAssertThrowsError(try StoreHttpClient(options: StoreHttpClientOptions(baseURL: "https://store.example.com", requestTimeoutSeconds: 0)))
        XCTAssertThrowsError(try StoreHttpClient(options: StoreHttpClientOptions(baseURL: "https://store.example.com", sseIdleTimeoutSeconds: .nan)))
        XCTAssertThrowsError(try StoreHttpClient(options: StoreHttpClientOptions(baseURL: "https://store.example.com", maxSSEFrameBytes: 0)))

        for validId in ["a", "0", "personal", "team-a_1", String(repeating: "z", count: 32)] {
            XCTAssertTrue(StoreConnectionPool.isValidStoreId(validId), validId)
        }
        for badId in ["", "-a", "_a", "Team", "a.b", "a/b", "a b", String(repeating: "z", count: 33)] {
            XCTAssertFalse(StoreConnectionPool.isValidStoreId(badId), badId)
        }

        let transport = MockStoreTransport()
        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            transport: transport
        ))
        for badDigest in ["", String(repeating: "a", count: 63), String(repeating: "a", count: 65), sampleDigest.uppercased(), String(repeating: "g", count: 64)] {
            do {
                _ = try await client.getBlob(badDigest)
                XCTFail("Expected invalidBlobDigest for \(badDigest)")
            } catch StoreClientError.invalidBlobDigest {
            }
        }
        do {
            _ = try await client.putBlob(Data([1]), contentType: "text/plain\r\nX-Bad: 1")
            XCTFail("Expected invalidHeaderValue")
        } catch StoreClientError.invalidHeaderValue {
        }
        XCTAssertEqual(transport.totalRequestCount, 0)
    }

    // MARK: - Discovery (/api/hello)

    func testHelloV2IsCredentialFreeAndValidatesProtocolVersion() async throws {
        let transport = MockStoreTransport(dataHandler: { req, _ in
            (Data(sampleHelloV2JSON.utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["x-imp-protocol-version": "2"]))
        })
        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com/stores/team-a",
            auth: .bearer("secret-token"),
            principal: "human:alice",
            transport: transport
        ))

        let hello = try await client.hello()
        XCTAssertEqual(hello.service, "impromptu")
        XCTAssertEqual(hello.role, "store")
        XCTAssertEqual(hello.instanceId, "inst_0123456789abcdef01234567")
        XCTAssertEqual(hello.displayName, "Personal Store")
        XCTAssertEqual(hello.protocolVersion, 2)
        XCTAssertEqual(hello.minProtocolVersion, 1)
        XCTAssertEqual(hello.storeApiPrefix, "/api/v1")
        XCTAssertEqual(hello.uiVersion, "none")
        XCTAssertEqual(hello.assetManifestHash, "none")
        XCTAssertEqual(hello.schemaVersion, 7)
        XCTAssertEqual(hello.minClientSchema, 1)
        XCTAssertEqual(hello.basePath, "/stores/team-a")
        XCTAssertEqual(hello.limits, HelloLimits(maxBlobBytes: 2_097_152, sseMaxGap: 2_000))
        XCTAssertEqual(hello.push, HelloPush(enabled: false, modes: [], webpushVapidPubkey: nil))
        XCTAssertNil(hello.oidc)
        XCTAssertTrue(hello.capabilities.contains("store.table_revs_v1"))

        let req = try XCTUnwrap(transport.dataRequests.first)
        XCTAssertEqual(req.url?.absoluteString, "https://store.example.com/stores/team-a/api/hello")
        XCTAssertEqual(req.httpMethod, "GET")
        XCTAssertEqual(req.value(forHTTPHeaderField: "x-imp-protocol-version"), "2")
        XCTAssertNil(req.value(forHTTPHeaderField: "Authorization"))
        XCTAssertNil(req.value(forHTTPHeaderField: "x-impromptu-principal"))
        XCTAssertFalse(req.httpShouldHandleCookies)
        XCTAssertEqual(req.cachePolicy, .reloadIgnoringLocalCacheData)

        // Wrong service -> 502.
        transport.setDataHandler { req, _ in
            (Data("{\"service\":\"other\",\"protocol_version\":2,\"min_protocol_version\":1}".utf8), makeHTTPResponse(url: req.url!, status: 200))
        }
        do {
            _ = try await client.hello()
            XCTFail("Expected 502")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 502)
        }

        // Incompatible or malformed version payloads (including v1 missing role/store_api_prefix) -> 426.
        let upgradeCases: [(String, UInt32?, UInt32?)] = [
            ("{\"service\":\"impromptu\",\"protocol_version\":1,\"min_protocol_version\":1}", 1, 1),
            ("{\"service\":\"impromptu\",\"protocol_version\":3,\"min_protocol_version\":3}", 3, 3),
            ("{\"service\":\"impromptu\",\"protocol_version\":2,\"min_protocol_version\":3}", 2, 3),
            ("{\"service\":\"impromptu\",\"protocol_version\":2,\"min_protocol_version\":0}", 2, 0),
            ("{\"service\":\"impromptu\",\"protocol_version\":2.5,\"min_protocol_version\":1}", nil, 1),
            ("{\"service\":\"impromptu\",\"protocol_version\":true,\"min_protocol_version\":1}", nil, 1),
            ("{\"service\":\"impromptu\",\"protocol_version\":\"2\",\"min_protocol_version\":1}", nil, 1),
            ("{\"service\":\"impromptu\",\"protocol_version\":-1,\"min_protocol_version\":1}", nil, 1),
        ]
        for (payload, expectedPV, expectedMV) in upgradeCases {
            transport.setDataHandler { req, _ in
                (Data(payload.utf8), makeHTTPResponse(url: req.url!, status: 200))
            }
            do {
                _ = try await client.hello()
                XCTFail("Expected 426 for \(payload)")
            } catch let err as StoreHttpError {
                XCTAssertEqual(err.status, 426, payload)
                XCTAssertEqual(err.code, .upgradeRequired, payload)
                XCTAssertTrue(err.isUpgradeRequired, payload)
                XCTAssertEqual(err.serverVersion, expectedPV, payload)
                XCTAssertEqual(err.minVersion, expectedMV, payload)
            }
        }

        // Direct HTTP 426 response.
        transport.setDataHandler { req, _ in
            (
                Data("{\"ok\":false,\"code\":\"E_UPGRADE_REQUIRED\",\"error\":\"upgrade\"}".utf8),
                makeHTTPResponse(url: req.url!, status: 426, headers: ["x-imp-protocol-version": "3"])
            )
        }
        do {
            _ = try await client.hello()
            XCTFail("Expected HTTP 426")
        } catch let err as StoreHttpError {
            XCTAssertTrue(err.isUpgradeRequired)
            XCTAssertEqual(err.serverVersion, 3)
            XCTAssertEqual(err.message, "upgrade")
        }
    }

    // MARK: - Commit & Retry

    func testCommitAutoUUIDAndIdempotentRetryOnNetworkDropOnly() async throws {
        let sleeps = LockedBox<[UInt64]>([])
        let transport = MockStoreTransport(dataHandler: { req, idx in
            if idx == 0 { throw HTTPTransportError.offline("drop") }
            if idx == 1 { throw URLError(.networkConnectionLost) }
            let body = """
            {"nodes":[],"edges":[],"events":[{"seq":42,"kind":"node.put","actor":"human:alice","target":"node:1","payload":{"ok":true},"created_at":1700000000}],"head_seq":42,"deduped":true}
            """
            return (Data(body.utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["x-imp-store-seq": "42"]))
        })
        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("  tok-1  "),
            principal: "human:alice",
            retryMs: 100,
            maxRetryMs: 1000,
            random: { 1.0 },
            sleep: { ms in sleeps.withLock { $0.append(ms) } },
            transport: transport
        ))

        let resp = try await client.commit(CommitRequest(ops: [.object(["op": .string("put")])]))
        XCTAssertTrue(Identifiers.isUUIDv4(resp.clientOpId))
        XCTAssertEqual(resp.clientOpId, resp.clientOpId.lowercased())
        XCTAssertEqual(resp.data.headSeq, 42)
        XCTAssertTrue(resp.data.deduped)
        XCTAssertFalse(resp.data.outcomeTruncated)
        XCTAssertEqual(resp.data.tableRows, [])
        XCTAssertEqual(resp.data.deletedRows, [])
        XCTAssertEqual(resp.data.events.first?.seq, 42)
        XCTAssertEqual(resp.header("X-Imp-Store-Seq"), "42")
        XCTAssertEqual(sleeps.value, [100, 200])

        let reqs = transport.dataRequests
        XCTAssertEqual(reqs.count, 3)
        for req in reqs {
            XCTAssertEqual(req.url?.absoluteString, "https://store.example.com/api/v1/commit")
            XCTAssertEqual(req.httpMethod, "POST")
            XCTAssertEqual(req.value(forHTTPHeaderField: "Authorization"), "Bearer tok-1")
            XCTAssertEqual(req.value(forHTTPHeaderField: "x-impromptu-principal"), "human:alice")
            XCTAssertEqual(req.value(forHTTPHeaderField: "x-imp-protocol-version"), "2")
            XCTAssertEqual(req.value(forHTTPHeaderField: "Content-Type"), "application/json")
            XCTAssertEqual(req.httpBody, reqs[0].httpBody)
            let obj = try jsonObject(try XCTUnwrap(req.httpBody))
            XCTAssertEqual(obj["client_op_id"] as? String, resp.clientOpId)
            XCTAssertEqual(Set(obj.keys), ["ops", "client_op_id"])
        }

        // Respects maxRetries exhaustion.
        let beforeExhaust = transport.dataRequests.count
        transport.setDataHandler { _, _ in throw HTTPTransportError.timeout("slow") }
        do {
            _ = try await client.commit(CommitRequest(ops: [], clientOpId: "fixed-id"), maxRetries: 1)
            XCTFail("Expected timeout")
        } catch HTTPTransportError.timeout {
        }
        XCTAssertEqual(transport.dataRequests.count - beforeExhaust, 2)

        // Never retries any HTTP status (4xx, 5xx, 3xx, 204).
        for (status, code) in [
            (400, "E_VALIDATION"),
            (401, "E_UNAUTHORIZED"),
            (403, "E_PERMISSION_DENIED"),
            (409, "E_PRECONDITION_FAILED"),
            (409, "E_IDEMPOTENCY_MISMATCH"),
            (426, "E_UPGRADE_REQUIRED"),
            (500, "E_INTERNAL"),
            (502, "E_UNAVAILABLE"),
            (503, "E_UNAVAILABLE"),
            (302, ""),
            (204, ""),
        ] {
            let before = transport.dataRequests.count
            transport.setDataHandler { req, _ in
                let body = code.isEmpty ? "" : "{\"ok\":false,\"code\":\"\(code)\",\"error\":\"no\"}"
                return (Data(body.utf8), makeHTTPResponse(url: req.url!, status: status))
            }
            do {
                _ = try await client.commit(CommitRequest(ops: []), maxRetries: 3)
                XCTFail("Expected error for \(status)")
            } catch let err as StoreHttpError {
                XCTAssertEqual(err.status, status)
                if status == 302 {
                    XCTAssertTrue(err.isRedirect)
                    XCTAssertEqual(err.code, .permissionDenied)
                } else if !code.isEmpty {
                    XCTAssertEqual(err.rawCode, code)
                }
            }
            XCTAssertEqual(transport.dataRequests.count - before, 1, "Must not retry HTTP \(status)")
        }

        // Never retries TLS failure or malformed JSON.
        let beforeTLS = transport.dataRequests.count
        transport.setDataHandler { _, _ in throw URLError(.serverCertificateUntrusted) }
        do {
            _ = try await client.commit(CommitRequest(ops: []), maxRetries: 3)
            XCTFail("Expected TLS failure")
        } catch HTTPTransportError.tlsFailed {
        }
        XCTAssertEqual(transport.dataRequests.count - beforeTLS, 1)

        let beforeBadJSON = transport.dataRequests.count
        transport.setDataHandler { req, _ in
            (Data("{broken".utf8), makeHTTPResponse(url: req.url!, status: 200))
        }
        do {
            _ = try await client.commit(CommitRequest(ops: []), maxRetries: 3)
            XCTFail("Expected decodingFailed")
        } catch StoreClientError.decodingFailed {
        }
        XCTAssertEqual(transport.dataRequests.count - beforeBadJSON, 1)

        // clear() during retry backoff aborts immediately with 401 and no further attempt.
        let inBackoff = LockedBox(false)
        let abortTransport = MockStoreTransport(dataHandler: { _, _ in
            throw HTTPTransportError.offline("drop")
        })
        let abortClient = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            sleep: { _ in
                inBackoff.withLock { $0 = true }
                try await Task.sleep(nanoseconds: 60_000_000_000)
            },
            transport: abortTransport
        ))
        let commitTask = Task { try await abortClient.commit(CommitRequest(ops: []), maxRetries: 3) }
        try await waitUntil("commit entered backoff") { inBackoff.value }
        abortClient.clear()
        do {
            _ = try await commitTask.value
            XCTFail("Expected 401 after clear() during backoff")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 401)
            XCTAssertEqual(err.code, .unauthorized)
        }
        XCTAssertEqual(abortTransport.dataRequests.count, 1)
    }

    // MARK: - Reads, Queries, TableRevs & Weak-ETag Cache

    func testReadQueryTableRevsAndWeakETagCache() async throws {
        struct FeedDTO: Decodable, Equatable, Sendable {
            let count: Int
        }

        let transport = MockStoreTransport()
        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok-a"),
            principal: "human:alice",
            maxCacheEntries: 2,
            transport: transport
        ))

        // tableRevs preserves {} vs null vs populated UInt64, and rejects missing key.
        transport.setDataHandler { req, idx in
            switch idx {
            case 0: return (Data("{\"revs\":{}}".utf8), makeHTTPResponse(url: req.url!, status: 200))
            case 1: return (Data("{\"revs\":null}".utf8), makeHTTPResponse(url: req.url!, status: 200))
            case 2: return (Data("{\"revs\":{\"items\":18446744073709551615}}".utf8), makeHTTPResponse(url: req.url!, status: 200))
            default: return (Data("{}".utf8), makeHTTPResponse(url: req.url!, status: 200))
            }
        }
        let emptyRevs = try await client.tableRevs([])
        XCTAssertEqual(emptyRevs.data.revs, [:])
        let nullRevs = try await client.tableRevs(["items"])
        XCTAssertNil(nullRevs.data.revs)
        let readRevs = try await client.read(ReadTableRevsRequest(tables: ["items"]))
        XCTAssertEqual(readRevs.data.revs, ["items": UInt64.max])
        XCTAssertEqual(transport.dataRequests[2].url?.path, "/api/v1/read")
        do {
            _ = try await client.tableRevs(["items"])
            XCTFail("Expected missing revs decode failure")
        } catch StoreClientError.decodingFailed {
        }

        // read + query + body_truncated.
        transport.setDataHandler { req, _ in
            if req.url?.path == "/api/v1/read" {
                return (Data("{\"result\":{\"id\":\"n1\"},\"body_truncated\":true}".utf8), makeHTTPResponse(url: req.url!, status: 200))
            }
            return (Data("{\"result\":{\"items\":[]}}".utf8), makeHTTPResponse(url: req.url!, status: 200))
        }
        let r1 = try await client.read(.read(read: .object(["id": .string("n1")])))
        XCTAssertTrue(r1.data.bodyTruncated)
        XCTAssertEqual(r1.data.result, .object(["id": .string("n1")]))
        let q1 = try await client.query(.activeNodesPage(limit: 5))
        XCTAssertFalse(q1.data.bodyTruncated)

        // Weak-ETag 304 caching on POST /api/v1/query.
        client.clearCache()
        let feedQuery = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "feed"))
        let etag1 = "W/\"feed:u1:v1:1:0:q1\""
        let step = LockedBox(0)
        transport.setDataHandler { req, _ in
            let s = step.withLock { v -> Int in defer { v += 1 }; return v }
            switch s {
            case 0:
                XCTAssertNil(req.value(forHTTPHeaderField: "If-None-Match"))
                return (
                    Data("{\"result\":{\"count\":7},\"body_truncated\":false}".utf8),
                    makeHTTPResponse(url: req.url!, status: 200, headers: [
                        "ETag": etag1,
                        "Cache-Control": "private, no-cache",
                        "x-imp-store-seq": "1",
                    ])
                )
            case 1:
                XCTAssertEqual(req.value(forHTTPHeaderField: "If-None-Match"), etag1)
                // Strong tag weakly matches W/"...".
                return (Data(), makeHTTPResponse(url: req.url!, status: 304, headers: ["ETag": "\"feed:u1:v1:1:0:q1\"", "x-imp-store-seq": "2"]))
            case 2:
                // 304 omitting ETag reuses cached ETag.
                return (Data(), makeHTTPResponse(url: req.url!, status: 304))
            case 3:
                // 304 with mismatched ETag evicts and throws.
                return (Data(), makeHTTPResponse(url: req.url!, status: 304, headers: ["ETag": "W/\"other\""]))
            case 4:
                // Unsolicited 304 without If-None-Match throws.
                XCTAssertNil(req.value(forHTTPHeaderField: "If-None-Match"))
                return (Data(), makeHTTPResponse(url: req.url!, status: 304, headers: ["ETag": etag1]))
            case 5:
                // no-store must not cache even when ETag is present.
                return (
                    Data("{\"result\":{\"count\":8},\"body_truncated\":false}".utf8),
                    makeHTTPResponse(url: req.url!, status: 200, headers: [
                        "ETag": etag1,
                        "Cache-Control": "private, NO-STORE",
                    ])
                )
            default:
                return (Data("{\"result\":{\"count\":9},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": etag1]))
            }
        }

        let p0 = try await client.query(feedQuery)
        XCTAssertFalse(p0.fromCache)
        XCTAssertEqual(p0.etag, etag1)
        XCTAssertEqual(transport.dataRequests.last?.url?.absoluteString, "https://store.example.com/api/v1/query")
        let p1 = try await client.query(feedQuery, as: FeedDTO.self)
        XCTAssertTrue(p1.fromCache)
        XCTAssertEqual(p1.data.result, FeedDTO(count: 7))
        XCTAssertEqual(p1.header("x-imp-store-seq"), "2")
        let p2 = try await client.query(feedQuery, as: FeedDTO.self)
        XCTAssertTrue(p2.fromCache)
        XCTAssertEqual(p2.etag, "\"feed:u1:v1:1:0:q1\"")

        do {
            _ = try await client.query(feedQuery)
            XCTFail("Expected 304 mismatch")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 304)
        }
        XCTAssertEqual(client.cacheSize, 0)

        do {
            _ = try await client.query(feedQuery)
            XCTFail("Expected unsolicited 304")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 304)
        }

        let pNoStore = try await client.query(feedQuery, as: FeedDTO.self)
        XCTAssertEqual(pNoStore.data.result.count, 8)
        XCTAssertEqual(client.cacheSize, 0)

        // LRU capacity = 2 with promotion on 304.
        let qA = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "p1"))
        let qB = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "p2"))
        let qC = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "p3"))
        transport.setDataHandler { req, _ in
            let bodyText = String(decoding: req.httpBody ?? Data(), as: UTF8.self)
            let name = bodyText.contains("\"p1\"") ? "p1" : bodyText.contains("\"p2\"") ? "p2" : "p3"
            let tag = "W/\"\(name)\""
            if req.value(forHTTPHeaderField: "If-None-Match") == tag {
                return (Data(), makeHTTPResponse(url: req.url!, status: 304, headers: ["ETag": tag]))
            }
            return (Data("{\"result\":{\"name\":\"\(name)\"},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": tag]))
        }
        _ = try await client.query(qA)
        _ = try await client.query(qB)
        XCTAssertEqual(client.cacheSize, 2)
        let p1Hit = try await client.query(qA) // promotes p1; p2 is now LRU
        XCTAssertTrue(p1Hit.fromCache)
        _ = try await client.query(qC) // evicts p2
        XCTAssertEqual(client.cacheSize, 2)
        let p1Still = try await client.query(qA)
        XCTAssertTrue(p1Still.fromCache)
        let p2Miss = try await client.query(qB)
        XCTAssertFalse(p2Miss.fromCache)

        // 403 evicts only the affected entry.
        transport.setDataHandler { req, _ in
            (Data("{\"ok\":false,\"code\":\"E_PERMISSION_DENIED\",\"error\":\"denied\"}".utf8), makeHTTPResponse(url: req.url!, status: 403))
        }
        do {
            _ = try await client.query(qA)
            XCTFail("Expected 403")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 403)
        }
        XCTAssertEqual(client.cacheSize, 1)

        // setPrincipal and setAuth wipe viewer-scoped cache.
        try client.setPrincipal("human:bob")
        XCTAssertEqual(client.cacheSize, 0)
        XCTAssertTrue(client.hasToken)
        transport.setDataHandler { req, _ in
            (Data("{\"result\":{\"v\":1},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "W/\"bob\""]))
        }
        _ = try await client.query(qA)
        XCTAssertEqual(client.cacheSize, 1)
        try client.setAuth(.bearer("tok-b"))
        XCTAssertEqual(client.cacheSize, 0)

        // clearCache() mid-flight: 200 skips stale write; 304 revalidates once uncached.
        transport.setDataHandler { req, _ in
            client.clearCache()
            return (Data("{\"result\":{\"v\":2},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "W/\"stale\""]))
        }
        _ = try await client.query(qA)
        XCTAssertEqual(client.cacheSize, 0)

        let revalQuery = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "reval"))
        let revalStep = LockedBox(0)
        transport.setDataHandler { req, _ in
            let s = revalStep.withLock { v -> Int in defer { v += 1 }; return v }
            switch s {
            case 0:
                return (Data("{\"result\":{\"count\":1},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "W/\"e1\""]))
            case 1:
                client.clearCache()
                return (Data(), makeHTTPResponse(url: req.url!, status: 304, headers: ["ETag": "W/\"e1\""]))
            default:
                XCTAssertNil(req.value(forHTTPHeaderField: "If-None-Match"))
                return (Data("{\"result\":{\"count\":2},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "W/\"e2\""]))
            }
        }
        _ = try await client.query(revalQuery, as: FeedDTO.self)
        let fresh = try await client.query(revalQuery, as: FeedDTO.self)
        XCTAssertFalse(fresh.fromCache)
        XCTAssertEqual(fresh.data.result, FeedDTO(count: 2))
        XCTAssertEqual(client.cacheSize, 1)

        // maxCacheEntries = 0 disables caching.
        let uncached = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            maxCacheEntries: 0,
            transport: transport
        ))
        _ = try await uncached.query(revalQuery, as: FeedDTO.self)
        XCTAssertEqual(uncached.cacheSize, 0)
    }

    // MARK: - Blobs

    func testPutBlobAndGetBlob() async throws {
        let payload = Data([0x00, 0xFF, 0x10, 0x42])
        let transport = MockStoreTransport(dataHandler: { req, idx in
            switch idx {
            case 0:
                let body = "{\"id\":\"\(sampleDigest)\",\"sha256\":\"\(sampleDigest)\",\"mime_type\":\"application/octet-stream\",\"size_bytes\":4,\"created\":true}"
                return (Data(body.utf8), makeHTTPResponse(url: req.url!, status: 201))
            case 1:
                let body = "{\"id\":\"\(sampleDigest)\",\"sha256\":\"\(sampleDigest)\",\"mime_type\":\"image/png\",\"size_bytes\":4,\"created\":false}"
                return (Data(body.utf8), makeHTTPResponse(url: req.url!, status: 200))
            default:
                return (payload, makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "\"\(sampleDigest)\""]))
            }
        })
        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            transport: transport
        ))

        let created = try await client.putBlob(payload)
        XCTAssertTrue(created.created)
        XCTAssertEqual(created.sizeBytes, 4)
        XCTAssertEqual(created.mimeType, "application/octet-stream")
        XCTAssertEqual(transport.dataRequests[0].httpMethod, "POST")
        XCTAssertEqual(transport.dataRequests[0].url?.path, "/api/v1/blobs")
        XCTAssertEqual(transport.dataRequests[0].value(forHTTPHeaderField: "Content-Type"), "application/octet-stream")

        let existing = try await client.putBlob(payload, sha256: sampleDigest, contentType: "image/png")
        XCTAssertFalse(existing.created)
        XCTAssertEqual(existing.mimeType, "image/png")
        XCTAssertEqual(transport.dataRequests[1].httpMethod, "PUT")
        XCTAssertEqual(transport.dataRequests[1].url?.path, "/api/v1/blobs/\(sampleDigest)")
        XCTAssertEqual(transport.dataRequests[1].value(forHTTPHeaderField: "Content-Type"), "image/png")

        let fetched = try await client.getBlob(sampleDigest)
        XCTAssertEqual(fetched.data, payload)
        XCTAssertEqual(fetched.contentType, "application/octet-stream")
        XCTAssertEqual(fetched.etag, "\"\(sampleDigest)\"")
        XCTAssertEqual(transport.dataRequests[2].value(forHTTPHeaderField: "Accept"), "*/*")
    }

    // MARK: - SSE Parser & Query Encoding

    func testSSEFrameParserByteByByteSplitUTF8CRLFAndBounds() throws {
        var raw = Data([0xEF, 0xBB, 0xBF]) // leading UTF-8 BOM
        raw.append(Data(":keepalive\r\n\r\n".utf8))
        raw.append(Data("id: 999\n\n".utf8)) // no data -> ignored
        raw.append(Data("event: hello\r\ndata: {\"msg\":\"é中🚀\"}\r\n\r\n".utf8))
        raw.append(Data("id: 12\revent: multi\rdata:  two\rdata:\ttab\rdata\rdata: \u{0301}x\r\r".utf8))
        raw.append(Data("id: 1\0bad\ndata: keep\n\n".utf8))
        raw.append(Data("id:\ndata: reset\n\n".utf8))
        raw.append(Data("event: partial\ndata: incomplete".utf8)) // no trailing blank line

        var parser = SSEFrameParser()
        var frames: [SSEFrame] = []
        for byte in raw {
            frames.append(contentsOf: try parser.feed(Data([byte])))
        }

        XCTAssertEqual(frames, [
            SSEFrame(event: "hello", id: nil, data: "{\"msg\":\"é中🚀\"}"),
            SSEFrame(event: "multi", id: "12", data: " two\n\ttab\n\n\u{0301}x"),
            SSEFrame(event: "", id: nil, data: "keep"),
            SSEFrame(event: "", id: "", data: "reset"),
        ])

        // Non-BOM 0xEF prefix is not silently swallowed.
        var badUTF8 = SSEFrameParser()
        XCTAssertThrowsError(try badUTF8.feed(Data([0xEF, 0x41, 0x0A]))) { err in
            XCTAssertEqual(err as? StoreClientError, .invalidSSEUTF8)
        }

        // Many `:keepalive` comments without blank line do not exhaust maxFrameBytes.
        var bounded = SSEFrameParser(maxFrameBytes: 32)
        for _ in 0..<20 {
            XCTAssertEqual(try bounded.feed(Data(":keepalive\n".utf8)), [])
        }
        XCTAssertThrowsError(try bounded.feed(Data(("data: " + String(repeating: "x", count: 40) + "\n").utf8))) { err in
            XCTAssertEqual(err as? StoreClientError, .sseFrameTooLarge(limit: 32))
        }
    }

    func testEventStreamQueryEncodingAndMutualExclusion() throws {
        let paramsQuery = EventStreamQuery(
            sinceSeq: 5,
            storeUid: "uid-1",
            schemaVersion: 7,
            handles: ["human:alice", "node:1"],
            filter: .params(
                includePrefixes: ["node."],
                excludePrefixes: ["tmp."],
                includeTags: ["c++", "a b"],
                excludeTags: ["muted"]
            )
        )
        let encoded = try StoreWire.buildEventStreamQuery(paramsQuery, hasLastEventId: false)
        XCTAssertEqual(
            encoded,
            "?exclude_prefixes=tmp.&exclude_tags=muted&handles=human%3Aalice%2Cnode%3A1&include_prefixes=node.&include_tags=c%2B%2B%2Ca%20b&schema_version=7&since_seq=5&store_uid=uid-1"
        )
        let resumed = try StoreWire.buildEventStreamQuery(paramsQuery, hasLastEventId: true)
        XCTAssertFalse(resumed.contains("since_seq"))

        let jsonQuery = EventStreamQuery(
            sinceSeq: 0,
            filter: .json(WatchFilter(includeTags: ["a+b"], excludeTags: ["b"]))
        )
        let jsonEncoded = try StoreWire.buildEventStreamQuery(jsonQuery, hasLastEventId: false)
        XCTAssertTrue(jsonEncoded.hasPrefix("?filter="))
        XCTAssertTrue(jsonEncoded.contains("a%2Bb"))
        XCTAssertTrue(jsonEncoded.hasSuffix("&since_seq=0"))
        XCTAssertFalse(jsonEncoded.contains("&exclude_tags="))
        XCTAssertFalse(jsonEncoded.contains("&include_tags="))
    }

    // MARK: - SSE Stream Lifecycle, Backoff, Fatal Stops & Cancellation

    func testOpenEventStreamLifecycleResumeResyncAndUnknownEvents() async throws {
        let seenHellos = LockedBox<[SseHelloPayload]>([])
        let seenEvents = LockedBox<[(StoreEvent, String)]>([])
        let seenHeartbeats = LockedBox<[UInt64]>([])
        let seenErrors = LockedBox<Int>(0)
        let lastIdAfterHello = LockedBox<String?>(nil)
        let streamRef = LockedBox<StoreEventStream?>(nil)

        let transport = MockStoreTransport(streamHandler: { req, idx in
            try await waitUntil("streamRef attached") { streamRef.value != nil }
            let ok = makeHTTPResponse(url: req.url!, status: 200, headers: ["Content-Type": "text/event-stream"])
            if idx == 0 {
                let eventJSON = "{\"seq\":11,\"kind\":\"node.put\",\"actor\":\"human:alice\",\"target\":\"node:1\",\"payload\":{},\"created_at\":1}"
                let payload = Data((
                    sampleSSEHello
                    + "id: 99\nevent: future_custom\ndata: not-valid-json\n\n"
                    + "id: 11\nevent: store_event\ndata: \(eventJSON)\n\n"
                    + "id: 12\nevent: heartbeat\ndata: {\"head_seq\":12}\n\n"
                ).utf8)
                return (ok, makeChunkStream([payload]))
            }
            return (ok, AsyncThrowingStream { $0.yield(Data(sampleSSEHello.utf8)) })
        })

        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            principal: "human:alice",
            retryMs: 0,
            maxRetryMs: 0,
            sleep: { _ in try Task.checkCancellation() },
            transport: transport
        ))

        let stream = client.openEventStream(EventStreamOptions(
            lastEventId: "10",
            query: EventStreamQuery(sinceSeq: 3, storeUid: "uid-1"),
            onHello: { h in
                let count = seenHellos.withLock { $0.append(h); return $0.count }
                if count == 1 {
                    lastIdAfterHello.withLock { $0 = streamRef.value?.lastEventId }
                } else if count == 2 {
                    streamRef.value?.close()
                }
            },
            onEvent: { ev, id in seenEvents.withLock { $0.append((ev, id)) } },
            onHeartbeat: { hb in seenHeartbeats.withLock { $0.append(hb.headSeq) } },
            onError: { _, _ in seenErrors.withLock { $0 += 1 } }
        ))
        streamRef.withLock { $0 = stream }

        let outcome = await stream.wait()
        XCTAssertNil(outcome)
        XCTAssertEqual(seenErrors.value, 0)
        XCTAssertEqual(lastIdAfterHello.value, "10")
        XCTAssertEqual(seenEvents.value.count, 1)
        XCTAssertEqual(seenEvents.value.first?.1, "11")
        XCTAssertEqual(seenHeartbeats.value, [12])
        XCTAssertEqual(stream.lastEventId, "12")

        XCTAssertEqual(transport.streamRequests.count, 2)
        XCTAssertEqual(transport.streamRequests[0].value(forHTTPHeaderField: "Last-Event-ID"), "10")
        XCTAssertEqual(transport.streamRequests[0].value(forHTTPHeaderField: "Accept"), "text/event-stream")
        XCTAssertEqual(transport.streamRequests[0].url?.query, "store_uid=uid-1")
        XCTAssertEqual(transport.streamRequests[1].value(forHTTPHeaderField: "Last-Event-ID"), "12")
        XCTAssertEqual(transport.streamRequests[1].url?.query, "store_uid=uid-1")

        // Starting without lastEventId sends since_seq, then drops since_seq on Last-Event-ID resume.
        let sinceStart = transport.streamRequests.count
        let sinceHellos = LockedBox(0)
        transport.setStreamHandler { req, idx in
            let ok = makeHTTPResponse(url: req.url!, status: 200)
            if idx == sinceStart {
                return (ok, makeChunkStream([Data((sampleSSEHello + "id: 15\nevent: heartbeat\ndata: {\"head_seq\":15}\n\n").utf8)]))
            }
            return (ok, AsyncThrowingStream { $0.yield(Data(sampleSSEHello.utf8)) })
        }
        let sinceStream = client.openEventStream(EventStreamOptions(
            query: EventStreamQuery(sinceSeq: 3, storeUid: "uid-1"),
            onHello: { _ in sinceHellos.withLock { $0 += 1 } }
        ))
        try await waitUntil("since_seq reconnect hello") { sinceHellos.value == 2 }
        sinceStream.close()
        _ = await sinceStream.wait()
        XCTAssertNil(transport.streamRequests[sinceStart].value(forHTTPHeaderField: "Last-Event-ID"))
        XCTAssertEqual(transport.streamRequests[sinceStart].url?.query, "since_seq=3&store_uid=uid-1")
        XCTAssertEqual(transport.streamRequests[sinceStart + 1].value(forHTTPHeaderField: "Last-Event-ID"), "15")
        XCTAssertEqual(transport.streamRequests[sinceStart + 1].url?.query, "store_uid=uid-1")

        // Verify all 5 ResyncReasons: *_changed clears ETag cache BEFORE onResync; others preserve it.
        transport.setDataHandler { req, _ in
            (Data("{\"result\":{\"ok\":true},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": "W/\"c1\""]))
        }
        let resyncQuery = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "feed"))
        for reason in ResyncReason.allCases {
            client.clearCache()
            _ = try await client.query(resyncQuery)
            XCTAssertEqual(client.cacheSize, 1)

            let cacheSizeInHandler = LockedBox<Int?>(nil)
            transport.setStreamHandler { req, _ in
                let frame = "id: 20\nevent: resync\ndata: {\"store_uid\":\"uid-1\",\"schema_version\":7,\"rev_epoch\":\"ep-2\",\"requested_since\":1,\"head_seq\":20,\"events_floor_seq\":10,\"max_gap\":2000,\"reason\":\"\(reason.rawValue)\"}\n\n"
                return (makeHTTPResponse(url: req.url!, status: 200), AsyncThrowingStream { $0.yield(Data(frame.utf8)) })
            }
            let s = client.openEventStream(EventStreamOptions(onResync: { r, payload in
                XCTAssertEqual(r, reason)
                XCTAssertEqual(payload.headSeq, 20)
                cacheSizeInHandler.withLock { $0 = client.cacheSize }
            }))
            try await waitUntil("resync \(reason.rawValue)") { cacheSizeInHandler.value != nil }
            s.close()
            _ = await s.wait()
            let expectedSize = reason.invalidatesETagCache ? 0 : 1
            XCTAssertEqual(cacheSizeInHandler.value, expectedSize, reason.rawValue)
            XCTAssertEqual(s.lastEventId, "20")
        }
    }

    func testOpenEventStreamBackoffGuardAgainstHelloEOFSpin() async throws {
        let clock = LockedBox<UInt64>(1_000)
        let delays = LockedBox<[UInt64]>([])
        let streamRef = LockedBox<StoreEventStream?>(nil)
        let eventFrame = "id: 1\nevent: store_event\ndata: {\"seq\":1,\"kind\":\"k\",\"actor\":\"human:a\",\"target\":\"n\",\"payload\":null,\"created_at\":0}\n\n"
        let resyncFrame = "id: 2\nevent: resync\ndata: {\"store_uid\":\"u\",\"schema_version\":1,\"rev_epoch\":\"e\",\"requested_since\":0,\"head_seq\":2,\"events_floor_seq\":0,\"max_gap\":10,\"reason\":\"gap_exceeded\"}\n\n"
        let heartbeatFrame = "id: 3\nevent: heartbeat\ndata: {\"head_seq\":3}\n\n"

        let transport = MockStoreTransport(streamHandler: { req, idx in
            let ok = makeHTTPResponse(url: req.url!, status: 200)
            switch idx {
            case 0, 1, 2:
                // hello -> immediate EOF (must back off: 100, 200, 400).
                return (ok, makeChunkStream([Data(sampleSSEHello.utf8)]))
            case 3:
                // hello + resync -> immediate EOF (must NOT reset: 800 cap).
                return (ok, makeChunkStream([Data((sampleSSEHello + resyncFrame).utf8)]))
            case 4:
                // hello -> immediate EOF stays capped at 800.
                return (ok, makeChunkStream([Data(sampleSSEHello.utf8)]))
            case 5:
                // store_event resets backoff -> 100.
                return (ok, makeChunkStream([Data((sampleSSEHello + eventFrame).utf8)]))
            case 6:
                // hello -> immediate EOF grows to 200.
                return (ok, makeChunkStream([Data(sampleSSEHello.utf8)]))
            case 7:
                // heartbeat resets backoff -> 100.
                return (ok, makeChunkStream([Data((sampleSSEHello + heartbeatFrame).utf8)]))
            case 8:
                // hello -> immediate EOF grows to 200.
                return (ok, makeChunkStream([Data(sampleSSEHello.utf8)]))
            default:
                // hello lasting >= minHealthyStreamMs (5000ms) resets backoff -> 100.
                return (ok, makeChunkStream([Data(sampleSSEHello.utf8)]))
            }
        })

        let helloCount = LockedBox(0)
        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            retryMs: 100,
            maxRetryMs: 800,
            minHealthyStreamMs: 5_000,
            random: { 1.0 },
            nowMs: { clock.value },
            sleep: { ms in
                let count = delays.withLock { $0.append(ms); return $0.count }
                if count == 10 {
                    streamRef.value?.close()
                    throw CancellationError()
                }
            },
            transport: transport
        ))

        let stream = client.openEventStream(EventStreamOptions(onHello: { _ in
            let n = helloCount.withLock { $0 += 1; return $0 }
            if n == 10 {
                clock.withLock { $0 += 5_000 }
            }
        }))
        streamRef.withLock { $0 = stream }
        let outcome = await stream.wait()
        XCTAssertNil(outcome)
        XCTAssertEqual(delays.value, [100, 200, 400, 800, 800, 100, 200, 100, 200, 100])
    }

    func testOpenEventStreamFatalStatusesRetryableStatusesAndCancellation() async throws {
        // Fatal HTTP statuses: 1 attempt, returns StoreHttpError, onError(..., true).
        for status in [401, 403, 426, 400, 404, 302, 204] {
            let transport = MockStoreTransport(streamHandler: { req, _ in
                let body = status == 426
                    ? Data("{\"ok\":false,\"code\":\"E_UPGRADE_REQUIRED\",\"error\":\"need v3\"}".utf8)
                    : Data()
                let headers = status == 426 ? ["x-imp-protocol-version": "3"] : [:]
                return (makeHTTPResponse(url: req.url!, status: status, headers: headers), makeChunkStream([body]))
            })
            let client = try StoreHttpClient(options: StoreHttpClientOptions(
                baseURL: "https://store.example.com",
                auth: .bearer("tok"),
                sleep: { _ in XCTFail("Must not sleep on fatal \(status)") },
                transport: transport
            ))
            let fatalFlag = LockedBox<Bool?>(nil)
            let stream = client.openEventStream(EventStreamOptions(onError: { _, fatal in
                fatalFlag.withLock { $0 = fatal }
            }))
            let err = await stream.wait()
            XCTAssertEqual(err?.status, status)
            XCTAssertEqual(fatalFlag.value, true)
            XCTAssertTrue(stream.isClosed)
            XCTAssertEqual(transport.streamRequests.count, 1)
            if status == 426 {
                XCTAssertEqual(err?.code, .upgradeRequired)
                XCTAssertEqual(err?.serverVersion, 3)
                XCTAssertEqual(err?.message, "need v3")
            }
        }

        // TLS error is fatal (no reconnect spin).
        let tlsTransport = MockStoreTransport(streamHandler: { _, _ in
            throw URLError(.serverCertificateUntrusted)
        })
        let tlsClient = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            sleep: { _ in XCTFail("Must not retry TLS failure") },
            transport: tlsTransport
        ))
        let tlsFatal = LockedBox<Bool?>(nil)
        let tlsStream = tlsClient.openEventStream(EventStreamOptions(onError: { _, fatal in
            tlsFatal.withLock { $0 = fatal }
        }))
        _ = await tlsStream.wait()
        XCTAssertEqual(tlsFatal.value, true)
        XCTAssertEqual(tlsTransport.streamRequests.count, 1)

        // Retryable HTTP statuses (408, 429, 503) reconnect and stop on subsequent 401.
        let retryTransport = MockStoreTransport(streamHandler: { req, idx in
            let statuses = [408, 429, 503, 401]
            return (makeHTTPResponse(url: req.url!, status: statuses[idx]), makeChunkStream([]))
        })
        let retryFlags = LockedBox<[Bool]>([])
        let retryClient = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            random: { .nan }, // exercises NaN-safe jitter fallback
            sleep: { _ in try Task.checkCancellation() },
            transport: retryTransport
        ))
        let retryStream = retryClient.openEventStream(EventStreamOptions(onError: { _, fatal in
            retryFlags.withLock { $0.append(fatal) }
        }))
        let retryOutcome = await retryStream.wait()
        XCTAssertEqual(retryOutcome?.status, 401)
        XCTAssertEqual(retryFlags.value, [false, false, false, true])
        XCTAssertEqual(retryTransport.streamRequests.count, 4)

        // Invalid Last-Event-ID fails closed with 0 requests.
        let badIdTransport = MockStoreTransport()
        let badIdClient = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            transport: badIdTransport
        ))
        let badIdStream = badIdClient.openEventStream(EventStreamOptions(lastEventId: "1\r\nX: 2"))
        let badIdErr = await badIdStream.wait()
        XCTAssertEqual(badIdErr?.status, 400)
        XCTAssertEqual(badIdErr?.code, .validation)
        XCTAssertEqual(badIdTransport.totalRequestCount, 0)

        // Cancelling the parent Task awaiting stream.wait() terminates cleanly with no onError.
        let opened = LockedBox(false)
        let terminated = LockedBox(false)
        let cancelErrors = LockedBox(0)
        let hangingTransport = MockStoreTransport(streamHandler: { req, _ in
            let s = AsyncThrowingStream<Data, any Error> { continuation in
                continuation.yield(Data(sampleSSEHello.utf8))
                continuation.onTermination = { _ in terminated.withLock { $0 = true } }
            }
            return (makeHTTPResponse(url: req.url!, status: 200), s)
        })
        let cancelClient = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://store.example.com",
            auth: .bearer("tok"),
            transport: hangingTransport
        ))
        let hanging = cancelClient.openEventStream(EventStreamOptions(
            onHello: { _ in opened.withLock { $0 = true } },
            onError: { _, _ in cancelErrors.withLock { $0 += 1 } }
        ))
        let waiter = Task { await hanging.wait() }
        try await waitUntil("SSE hello before cancel") { opened.value }
        waiter.cancel()
        let waitResult = await waiter.value
        XCTAssertNil(waitResult)
        XCTAssertTrue(hanging.isClosed)
        XCTAssertTrue(terminated.value)
        XCTAssertEqual(cancelErrors.value, 0)
    }

    // MARK: - StoreConnectionPool & Token Store Isolation

    func testStoreConnectionPoolIsolationTokenStoreAndClear() async throws {
        let tokenStore = FailingDeleteTokenStore()
        let transports = LockedBox<[String: MockStoreTransport]>([:])
        let pool = StoreConnectionPool(tokenStore: tokenStore) { storeId in
            let t = MockStoreTransport(
                dataHandler: { req, _ in
                    let tag = "W/\"\(storeId)\""
                    if req.value(forHTTPHeaderField: "If-None-Match") == tag {
                        return (Data(), makeHTTPResponse(url: req.url!, status: 304, headers: ["ETag": tag]))
                    }
                    return (Data("{\"result\":{\"store\":\"\(storeId)\"},\"body_truncated\":false}".utf8), makeHTTPResponse(url: req.url!, status: 200, headers: ["ETag": tag]))
                },
                streamHandler: { req, _ in
                    let s = AsyncThrowingStream<Data, any Error> { continuation in
                        continuation.yield(Data(sampleSSEHello.utf8))
                    }
                    return (makeHTTPResponse(url: req.url!, status: 200), s)
                }
            )
            transports.withLock { $0[storeId] = t }
            return t
        }

        let a = try await pool.register(
            storeId: "personal",
            options: StoreHttpClientOptions(baseURL: "https://a.example.com", auth: .bearer("tok-A"), principal: "human:alice")
        )
        let b = try await pool.register(
            storeId: "team-b",
            options: StoreHttpClientOptions(baseURL: "https://b.example.com/stores/team-b", auth: .bearer("tok-B"), principal: "human:alice")
        )
        let ids = await pool.storeIds()
        XCTAssertEqual(ids, ["personal", "team-b"])
        XCTAssertEqual(try tokenStore.loadToken(storeId: "personal"), "tok-A")
        XCTAssertEqual(try tokenStore.loadToken(storeId: "team-b"), "tok-B")

        let poolQuery = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "feed"))
        let pa = try await a.query(poolQuery)
        let pb = try await b.query(poolQuery)
        XCTAssertEqual(pa.data.result, .object(["store": .string("personal")]))
        XCTAssertEqual(pb.data.result, .object(["store": .string("team-b")]))
        let tA = try XCTUnwrap(transports.value["personal"])
        let tB = try XCTUnwrap(transports.value["team-b"])
        XCTAssertEqual(tA.dataRequests[0].value(forHTTPHeaderField: "Authorization"), "Bearer tok-A")
        XCTAssertEqual(tB.dataRequests[0].value(forHTTPHeaderField: "Authorization"), "Bearer tok-B")
        XCTAssertNil(tB.dataRequests[0].value(forHTTPHeaderField: "If-None-Match"))

        // Failed register must not wipe existing healthy client.
        do {
            _ = try await pool.register(
                storeId: "personal",
                options: StoreHttpClientOptions(baseURL: "https://a.example.com", auth: .bearer("bad token"))
            )
            XCTFail("Expected invalidToken")
        } catch StoreClientError.invalidToken {
        }
        XCTAssertTrue(a.hasToken)
        XCTAssertEqual(a.cacheSize, 1)

        // Open SSE on both stores, then clearStore("personal").
        let sawA = LockedBox(false)
        let sawB = LockedBox(false)
        let streamA = a.openEventStream(EventStreamOptions(onHello: { _ in sawA.withLock { $0 = true } }))
        let streamB = b.openEventStream(EventStreamOptions(onHello: { _ in sawB.withLock { $0 = true } }))
        try await waitUntil("both SSE hellos") { sawA.value && sawB.value }

        let hitsBeforeClear = tA.totalRequestCount
        let removedFirst = try await pool.clearStore("personal")
        let removedSecond = try await pool.clearStore("personal")
        let removedInvalid = try await pool.clearStore("INVALID")
        XCTAssertTrue(removedFirst)
        XCTAssertFalse(removedSecond)
        XCTAssertFalse(removedInvalid)
        let missingA = await pool.client(for: "personal")
        XCTAssertNil(missingA)
        XCTAssertNil(try tokenStore.loadToken(storeId: "personal"))
        XCTAssertFalse(a.hasToken)
        XCTAssertTrue(a.isCleared)
        XCTAssertEqual(a.cacheSize, 0)
        XCTAssertEqual(tA.invalidateCount, 1)
        XCTAssertTrue(streamA.isClosed)
        let streamAOutcome = await streamA.wait()
        XCTAssertNil(streamAOutcome)

        // Retained client fails closed with 401 and zero network calls.
        do {
            _ = try await a.query(poolQuery)
            XCTFail("Expected 401 on cleared client")
        } catch let err as StoreHttpError {
            XCTAssertEqual(err.status, 401)
            XCTAssertEqual(err.code, .unauthorized)
        }
        let deadStream = a.openEventStream()
        let deadErr = await deadStream.wait()
        XCTAssertEqual(deadErr?.status, 401)
        XCTAssertEqual(tA.totalRequestCount, hitsBeforeClear)

        // Sibling store B remains intact (cache hit + live stream).
        XCTAssertFalse(streamB.isClosed)
        let pbHit = try await b.query(poolQuery)
        XCTAssertTrue(pbHit.fromCache)

        // setToken rotates token, wipes cache, and cancels streamB.
        try await pool.setToken("tok-B2", for: "team-b")
        XCTAssertEqual(try tokenStore.loadToken(storeId: "team-b"), "tok-B2")
        XCTAssertEqual(b.cacheSize, 0)
        XCTAssertTrue(streamB.isClosed)
        _ = await streamB.wait()

        // registerFromStoredToken loads persisted token and clears prior retained client.
        let b2 = try await pool.registerFromStoredToken(
            storeId: "team-b",
            options: StoreHttpClientOptions(baseURL: "https://b.example.com/stores/team-b")
        )
        XCTAssertTrue(b.isCleared)
        XCTAssertTrue(b2.hasToken)
        _ = try await b2.query(poolQuery)
        XCTAssertEqual(transports.value["team-b"]?.dataRequests.last?.value(forHTTPHeaderField: "Authorization"), "Bearer tok-B2")

        do {
            _ = try await pool.registerFromStoredToken(
                storeId: "personal",
                options: StoreHttpClientOptions(baseURL: "https://a.example.com")
            )
            XCTFail("Expected missingStoredToken")
        } catch StoreClientError.missingStoredToken("personal") {
        }

        // persistToken: false clears any prior stored token.
        let b3 = try await pool.register(
            storeId: "team-b",
            options: StoreHttpClientOptions(baseURL: "https://b.example.com", auth: .bearer("tok-ephem")),
            persistToken: false
        )
        XCTAssertTrue(b2.isCleared)
        XCTAssertTrue(b3.hasToken)
        XCTAssertNil(try tokenStore.loadToken(storeId: "team-b"))

        // clearAll still wipes in-memory state even if tokenStore.deleteAllTokens throws.
        tokenStore.failDeletes.withLock { $0 = true }
        do {
            try await pool.clearAll()
            XCTFail("Expected keychainStatus error")
        } catch StoreClientError.keychainStatus(-25308) {
        }
        let remaining = await pool.count
        XCTAssertEqual(remaining, 0)
        XCTAssertTrue(b3.isCleared)
        XCTAssertFalse(b3.hasToken)

        #if canImport(Security)
        let keychain = KeychainStoreTokenStore()
        XCTAssertNotEqual(keychain.service, ImpromptuConstants.keychainService)
        XCTAssertEqual(keychain.service, StoreHttpProtocol.keychainService)
        XCTAssertThrowsError(try keychain.loadToken(storeId: "BAD/ID"))
        XCTAssertThrowsError(try keychain.saveToken("bad token", storeId: "valid"))
        #endif
    }

    // MARK: - Real URLSession + URLProtocol (Redirect Refusal & bytes(for:) SSE)

    func testURLSessionStoreTransportConfigRedirectRefusalAndBytesSSE() async throws {
        let cfg = URLSessionStoreTransport.makeSessionConfiguration()
        XCTAssertNil(cfg.urlCache)
        XCTAssertNil(cfg.httpCookieStorage)
        XCTAssertNil(cfg.urlCredentialStorage)
        XCTAssertFalse(cfg.httpShouldSetCookies)
        XCTAssertEqual(cfg.httpCookieAcceptPolicy, .never)
        XCTAssertEqual(cfg.requestCachePolicy, .reloadIgnoringLocalCacheData)
        #if canImport(Darwin)
        XCTAssertFalse(cfg.waitsForConnectivity)
        #endif

        let originHost = "store-origin.test.invalid"
        let evilHost = "store-evil.test.invalid"
        let evilHits = LockedBox<[URLRequest]>([])
        let helloReq = LockedBox<URLRequest?>(nil)
        let redirectStatus = LockedBox<Int?>(nil)

        StubStoreURLProtocol.register(host: evilHost) { req, proto in
            evilHits.withLock { $0.append(req) }
            proto.client?.urlProtocol(proto, didReceive: makeHTTPResponse(url: req.url!, status: 200), cacheStoragePolicy: .notAllowed)
            proto.client?.urlProtocol(proto, didLoad: Data("{\"leaked\":true}".utf8))
            proto.client?.urlProtocolDidFinishLoading(proto)
        }
        StubStoreURLProtocol.register(host: originHost) { req, proto in
            let url = req.url!
            if url.path == "/api/hello" {
                helloReq.withLock { $0 = req }
                proto.client?.urlProtocol(proto, didReceive: makeHTTPResponse(url: url, status: 200), cacheStoragePolicy: .notAllowed)
                proto.client?.urlProtocol(proto, didLoad: Data(sampleHelloV2JSON.utf8))
                proto.client?.urlProtocolDidFinishLoading(proto)
                return
            }
            if let code = redirectStatus.value {
                let target = URL(string: "https://\(evilHost)/steal")!
                let resp = makeHTTPResponse(url: url, status: code, headers: ["Location": target.absoluteString])
                var newReq = URLRequest(url: target)
                newReq.allHTTPHeaderFields = req.allHTTPHeaderFields
                proto.client?.urlProtocol(proto, wasRedirectedTo: newReq, redirectResponse: resp)
                DispatchQueue.global().asyncAfter(deadline: .now() + 0.05) {
                    guard !proto.isStopped else { return }
                    proto.client?.urlProtocol(proto, didReceive: resp, cacheStoragePolicy: .notAllowed)
                    proto.client?.urlProtocolDidFinishLoading(proto)
                }
                return
            }
            if url.path == "/api/v1/events" {
                let resp = makeHTTPResponse(url: url, status: 200, headers: ["Content-Type": "text/event-stream"])
                proto.client?.urlProtocol(proto, didReceive: resp, cacheStoragePolicy: .notAllowed)
                let body = Array((
                    sampleSSEHello
                    + ":keepalive\r\n\r\n"
                    + "id: 7\r\nevent: store_event\r\ndata: {\"seq\":7,\"kind\":\"k\",\"actor\":\"human:alice\",\"target\":\"n\",\"payload\":{\"t\":\"🚀\"},\"created_at\":5}\r\n\r\n"
                    + "id: 8\nevent: heartbeat\ndata: {\"head_seq\":8}\n\n"
                ).utf8)
                // Split into small chunks to cross UTF-8 and CRLF boundaries over URLSession.bytes.
                var offset = 0
                while offset < body.count {
                    let end = min(offset + 3, body.count)
                    proto.client?.urlProtocol(proto, didLoad: Data(body[offset..<end]))
                    offset = end
                }
                proto.client?.urlProtocolDidFinishLoading(proto)
                return
            }
            proto.client?.urlProtocol(proto, didReceive: makeHTTPResponse(url: url, status: 200), cacheStoragePolicy: .notAllowed)
            proto.client?.urlProtocol(proto, didLoad: Data("{\"result\":{\"ok\":true},\"body_truncated\":false}".utf8))
            proto.client?.urlProtocolDidFinishLoading(proto)
        }
        defer { StubStoreURLProtocol.unregister(hosts: [originHost, evilHost]) }

        let transport = URLSessionStoreTransport(protocolClasses: [StubStoreURLProtocol.self])
        let client = try StoreHttpClient(options: StoreHttpClientOptions(
            baseURL: "https://\(originHost)",
            auth: .bearer("real-session-secret"),
            principal: "human:alice",
            transport: transport
        ))

        // Unauthenticated /api/hello over real URLSession.
        let hello = try await client.hello()
        XCTAssertEqual(hello.protocolVersion, 2)
        XCTAssertNil(helloReq.value?.value(forHTTPHeaderField: "Authorization"))
        XCTAssertNil(helloReq.value?.value(forHTTPHeaderField: "x-impromptu-principal"))
        XCTAssertEqual(helloReq.value?.httpShouldHandleCookies, false)

        // 302 and 307 redirect refusal on unary and SSE.
        let checkQuery = QueryRequest.taggedPage(query: TaggedPageQuery(tag: "feed"))
        for code in [302, 307] {
            redirectStatus.withLock { $0 = code }
            do {
                _ = try await client.query(checkQuery)
                XCTFail("Expected refused \(code) redirect")
            } catch let err as StoreHttpError {
                XCTAssertEqual(err.status, code)
                XCTAssertTrue(err.isRedirect)
                XCTAssertEqual(err.code, .permissionDenied)
            }
            let sse = client.openEventStream()
            let sseErr = await sse.wait()
            XCTAssertEqual(sseErr?.status, code)
            XCTAssertEqual(sseErr?.isRedirect, true)
            XCTAssertEqual(sseErr?.code, .permissionDenied)
        }
        XCTAssertTrue(evilHits.value.isEmpty, "Redirect target must never receive a request")

        // Real URLSession.bytes(for:delegate:) SSE streaming.
        redirectStatus.withLock { $0 = nil }
        let gotHello = LockedBox(false)
        let gotEvent = LockedBox<StoreEvent?>(nil)
        let gotHeartbeat = LockedBox<UInt64?>(nil)
        let stream = client.openEventStream(EventStreamOptions(
            onHello: { _ in gotHello.withLock { $0 = true } },
            onEvent: { ev, _ in gotEvent.withLock { $0 = ev } },
            onHeartbeat: { hb in gotHeartbeat.withLock { $0 = hb.headSeq } }
        ))
        try await waitUntil("URLSession SSE heartbeat") { gotHeartbeat.value != nil }
        stream.close()
        let sseOutcome = await stream.wait()
        XCTAssertNil(sseOutcome)
        XCTAssertTrue(gotHello.value)
        XCTAssertEqual(gotEvent.value?.payload, .object(["t": .string("🚀")]))
        XCTAssertEqual(gotHeartbeat.value, 8)
        XCTAssertEqual(stream.lastEventId, "8")

        // clear() invalidates session; setAuth() cleanly re-arms a fresh ephemeral session.
        client.clear()
        try client.setAuth(.bearer("rotated-secret"))
        let after = try await client.query(checkQuery)
        XCTAssertEqual(after.data.result, .object(["ok": .bool(true)]))
    }
}
