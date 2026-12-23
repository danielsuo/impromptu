import Foundation
import XCTest
@testable import ImpromptuIOSCore

private final class MockHTTPTransport: HTTPTransport, @unchecked Sendable {
    typealias Handler = @Sendable (HTTPRequest) async throws -> HTTPResponse

    private let lock = NSLock()
    private var handler: Handler
    private var recorded: [HTTPRequest] = []

    init(handler: @escaping Handler) {
        self.handler = handler
    }

    func setHandler(_ handler: @escaping Handler) {
        lock.lock()
        self.handler = handler
        lock.unlock()
    }

    var requests: [HTTPRequest] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    private func recordAndGetHandler(_ request: HTTPRequest) -> Handler {
        lock.lock()
        defer { lock.unlock() }
        recorded.append(request)
        return handler
    }

    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        let current = recordAndGetHandler(request)
        return try await current(request)
    }
}

private final class MockPartitionManager: WebDataPartitionManaging, @unchecked Sendable {
    enum Event: Equatable, Sendable {
        case detach(String)
        case clearHTTPCache(UUID)
        case removeStore(UUID)
        case removeAllData(UUID)
    }

    struct InUseError: Error {}

    private let lock = NSLock()
    private var recorded: [Event] = []
    private var failRemoveCount: Int

    init(failRemoveCount: Int = 0) {
        self.failRemoveCount = failRemoveCount
    }

    var events: [Event] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    private func record(_ event: Event) {
        lock.lock()
        recorded.append(event)
        lock.unlock()
    }

    private func recordRemoveAndShouldFail(_ uuid: UUID) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        recorded.append(.removeStore(uuid))
        let shouldFail = failRemoveCount > 0
        if shouldFail { failRemoveCount -= 1 }
        return shouldFail
    }

    func detachAndDeallocateWebView(pairingId: String) async {
        record(.detach(pairingId))
    }

    func clearHTTPCache(uuid: UUID) async {
        record(.clearHTTPCache(uuid))
    }

    func removeDataStore(uuid: UUID) async throws {
        if recordRemoveAndShouldFail(uuid) {
            throw InUseError()
        }
    }

    func removeAllWebsiteData(uuid: UUID) async {
        record(.removeAllData(uuid))
    }
}

private final class CounterBox: @unchecked Sendable {
    private let lock = NSLock()
    private var value = 0

    @discardableResult
    func increment() -> Int {
        lock.lock()
        defer { lock.unlock() }
        value += 1
        return value
    }

    var count: Int {
        lock.lock()
        defer { lock.unlock() }
        return value
    }
}

final class ImpromptuIOSCoreTests: XCTestCase {
    private let pairingA = "11111111-2222-4333-8444-555555555555"
    private let pairingB = "aaaaaaaa-bbbb-4ccc-9ddd-eeeeeeeeeeee"
    private let instanceA = "inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2"
    private let baseNowMs: Int64 = 1_700_000_000_000

    private func makeHelloData(
        instanceId: String? = nil,
        protocolVersion: Int = 1,
        minProtocolVersion: Int = 1,
        uiVersion: String = "v1_abc",
        basePath: String = ""
    ) -> Data {
        let iid = instanceId ?? instanceA
        let json = """
        {
          "service": "impromptu",
          "instance_id": "\(iid)",
          "display_name": "Home Lab",
          "protocol_version": \(protocolVersion),
          "min_protocol_version": \(minProtocolVersion),
          "ui_version": "\(uiVersion)",
          "asset_manifest_hash": "hash_1234",
          "schema_version": 2,
          "min_client_schema": 1,
          "base_path": "\(basePath)",
          "auth_modes": ["device_pair", "bearer_token", "cookie"],
          "capabilities": ["auth.device_tokens", "auth.session_bridge"],
          "limits": { "max_blob_bytes": 2097152, "sse_max_gap": 2000 },
          "push": { "enabled": false, "modes": [], "webpush_vapid_pubkey": null },
          "oidc": null
        }
        """
        return Data(json.utf8)
    }

    private func makeTokenPairData(
        deviceId: String = "dev_1",
        instanceId: String? = nil,
        access: String = "acc_1",
        refresh: String = "ref_1"
    ) -> Data {
        let iid = instanceId ?? instanceA
        let json = """
        {
          "device_id": "\(deviceId)",
          "instance_id": "\(iid)",
          "principal": "human:owner",
          "scopes": ["owner"],
          "access_token": "\(access)",
          "access_expires_in": 900,
          "refresh_token": "\(refresh)",
          "refresh_expires_in": 2592000
        }
        """
        return Data(json.utf8)
    }

    private func makeSessionResponse(
        token: String = "sess_1",
        path: String = "/",
        secure: Bool = true,
        expiresIn: Int64 = 900
    ) -> HTTPResponse {
        let sec = secure ? "; Secure" : ""
        let body = """
        {
          "ok": true,
          "device_id": "dev_1",
          "principal": "human:owner",
          "scopes": ["owner"],
          "expires_in": \(expiresIn),
          "expires_at_ms": \(baseNowMs + expiresIn * 1_000)
        }
        """
        return HTTPResponse(
            statusCode: 200,
            headers: [
                "Content-Type": "application/json",
                "Set-Cookie": "imp_ui_session=\(token); HttpOnly; SameSite=Lax; Path=\(path); Max-Age=\(expiresIn)\(sec)",
            ],
            body: Data(body.utf8)
        )
    }

    private func makeSavedInstance(
        pairingId: String,
        instanceId: String? = nil,
        baseURL: String = "https://lab.example.com",
        warmedVersion: String? = "v1_abc",
        queued: Int = 3
    ) throws -> SavedInstance {
        let shell: OfflineShellState? = try warmedVersion.map {
            try OfflineShellState(
                warmedUIVersion: $0,
                assetManifestHash: "hash_1234",
                schemaVersion: 2,
                warmedAtMs: baseNowMs - 1_000,
                assetCount: 42,
                decodedBytes: 1_048_576,
                needsRewarm: false
            )
        }
        return SavedInstance(
            pairingId: pairingId,
            instanceId: instanceId ?? instanceA,
            baseURL: baseURL,
            displayName: nil,
            alias: nil,
            lastConnectedAtMs: baseNowMs - 5_000,
            lastActiveAtMs: baseNowMs - 5_000,
            handshake: CachedHandshake(
                protocolVersion: 1,
                minProtocolVersion: 1,
                uiVersion: warmedVersion ?? "v1_abc",
                authModes: ["device_pair"],
                capabilities: ["auth.session_bridge"]
            ),
            offlineShell: shell,
            queuedOutboxCount: queued,
            unreadCount: 2
        )
    }

    private func makeCredentials(
        pairingId: String,
        origin: String = "https://lab.example.com",
        basePath: String = "",
        instanceId: String? = nil,
        access: String = "acc_0",
        accessExpiresAtMs: Int64? = nil,
        refresh: String = "ref_0",
        refreshExpiresAtMs: Int64? = nil
    ) -> PairingCredentials {
        PairingCredentials(
            pairingId: pairingId,
            origin: origin,
            basePath: basePath,
            instanceId: instanceId ?? instanceA,
            deviceId: "dev_1",
            principal: "human:owner",
            scopes: ["owner"],
            accessToken: access,
            accessExpiresAtMs: accessExpiresAtMs ?? (baseNowMs + 900_000),
            refreshToken: refresh,
            refreshExpiresAtMs: refreshExpiresAtMs ?? (baseNowMs + 86_400_000)
        )
    }

    // MARK: - Canonical Identifier Defaults

    func testCanonicalIdentifierDefaults() {
        XCTAssertEqual(ImpromptuConstants.defaultBundleIdentifier, "is.suo.impromptu")
        XCTAssertEqual(ImpromptuConstants.keychainService, "is.suo.impromptu.pairing.v1")
        XCTAssertEqual(ImpromptuConstants.urlScheme, "impromptu")
        XCTAssertEqual(ImpromptuConstants.registryStorageKey, "imp.instances.v1")
    }

    func testUserDefaultsRegistryStoreUsesStandardContainer() throws {
        let key = "imp.instances.test.\(UUID().uuidString)"
        defer { UserDefaults.standard.removeObject(forKey: key) }

        let store = UserDefaultsRegistryStore(key: key)
        XCTAssertEqual(try store.load(), .empty)

        let inst = try makeSavedInstance(pairingId: pairingA, baseURL: "https://a.example.com", warmedVersion: "v1", queued: 2)
        let saved = InstanceRegistry(activePairingId: pairingA, instances: [inst])
        try store.save(saved)
        XCTAssertNotNil(UserDefaults.standard.data(forKey: key))
        XCTAssertEqual(try UserDefaultsRegistryStore(key: key).load(), saved)
    }

    // MARK: - URL Normalization & impromptu:// URI Parsing

    func testServerURLNormalizationAndSchemeValidation() throws {
        let bare = try NormalizedServerURL.parse("lab.example.com:8443/imp///")
        XCTAssertEqual(bare.baseURLString, "https://lab.example.com:8443/imp")
        XCTAssertEqual(bare.origin.serialized, "https://lab.example.com:8443")
        XCTAssertEqual(bare.basePath, "/imp")
        XCTAssertTrue(bare.isHTTPS)

        let defaultPort = try NormalizedServerURL.parse("HTTPS://Lab.Example.COM:443/")
        XCTAssertEqual(defaultPort.baseURLString, "https://lab.example.com")
        XCTAssertEqual(defaultPort.basePath, "")

        let cgnat = try NormalizedServerURL.parse("https://100.64.12.3:7700")
        XCTAssertTrue(cgnat.isTailscaleCGNAT)
        XCTAssertFalse(cgnat.isLocalNetworkHost)
        XCTAssertThrowsError(try NormalizedServerURL.parse("http://100.64.12.3:7700"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("http://node.tail.ts.net"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("http://lab.example.com"))

        let lan = try NormalizedServerURL.parse("http://192.168.1.20:7700")
        XCTAssertTrue(lan.isLocalNetworkHost)

        XCTAssertThrowsError(try NormalizedServerURL.parse("https://user:pass@lab.example.com"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("javascript:alert(1)"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("file:///etc/passwd"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("https://lab.example.com/imp?token=abc"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("https://lab.example.com/imp/../admin"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("https://lab.example.com/imp/%2e%2e"))
        XCTAssertThrowsError(try NormalizedServerURL.parse("lab.example.com", requireExplicitScheme: true))

        XCTAssertNotNil(NormalizedServerURL.validateExternalURL("https://example.org/docs"))
        XCTAssertNotNil(NormalizedServerURL.validateExternalURL("http://127.0.0.1:7700/"))
        XCTAssertNil(NormalizedServerURL.validateExternalURL("javascript:alert(1)"))
        XCTAssertNil(NormalizedServerURL.validateExternalURL("data:text/html,hi"))
        XCTAssertNil(NormalizedServerURL.validateExternalURL("file:///tmp/x"))
        XCTAssertNil(NormalizedServerURL.validateExternalURL("impromptu://pair?v=1"))
        XCTAssertNil(NormalizedServerURL.validateExternalURL("https://u:p@example.org"))
    }

    func testImpromptuURIParsing() throws {
        let pairURI = "impromptu://pair?v=1&url=https%3A%2F%2Flab.example.com%2Fimp%2F&code=K7M4-P9Q2&iid=\(instanceA)"
        guard case let .pair(_, serverURL, code, iid) = try ImpromptuURI.parse(pairURI) else {
            return XCTFail("Expected pair URI")
        }
        XCTAssertEqual(serverURL.baseURLString, "https://lab.example.com/imp")
        XCTAssertEqual(code, "K7M4-P9Q2")
        XCTAssertEqual(iid, instanceA)

        let openURI = "impromptu://open?instance=\(instanceA)&view=chat&channel=ops&thread=msg-123"
        guard case let .open(openIid, route) = try ImpromptuURI.parse(openURI) else {
            return XCTFail("Expected open URI")
        }
        XCTAssertEqual(openIid, instanceA)
        XCTAssertEqual(route.view, "chat")
        XCTAssertEqual(route.channel, "ops")
        XCTAssertEqual(route.thread, "msg-123")

        guard case let .authCallback(cbCode, state, err) = try ImpromptuURI.parse("impromptu://auth/callback?code=c1&state=s1") else {
            return XCTFail("Expected auth callback URI")
        }
        XCTAssertEqual(cbCode, "c1")
        XCTAssertEqual(state, "s1")
        XCTAssertNil(err)

        XCTAssertThrowsError(try ImpromptuURI.parse("impromptu://pair?v=2&url=https%3A%2F%2Flab.example.com&code=K7M4"))
        XCTAssertThrowsError(try ImpromptuURI.parse("impromptu://pair?v=1&url=javascript%3Aalert(1)&code=K7M4"))
        XCTAssertThrowsError(try ImpromptuURI.parse("impromptu://pair?v=1&url=https%3A%2F%2Fu%3Ap%40lab.example.com&code=K7M4"))
        XCTAssertThrowsError(try ImpromptuURI.parse("impromptu://open?instance=\(instanceA)&view=bad/view"))
        XCTAssertThrowsError(try ImpromptuURI.parse("impromptu://pair?v=1&v=1&url=https%3A%2F%2Flab.example.com&code=K7M4"))
        XCTAssertThrowsError(try ImpromptuURI.parse("impromptu://exec?cmd=ls"))
    }

    // MARK: - InstanceRegistry v1 & Missing-Keychain Restore

    func testRegistryRoundTripExplicitNullsAndMissingKeychainRestore() async throws {
        // Two servers reporting the same instance_id remain isolated by distinct UUIDv4 pairing_id.
        let instA = try makeSavedInstance(pairingId: pairingA, baseURL: "https://a.example.com", warmedVersion: "v1", queued: 4)
        let instB = try makeSavedInstance(pairingId: pairingB, baseURL: "https://b.example.com", warmedVersion: "v2", queued: 7)
        let initial = InstanceRegistry(activePairingId: pairingA, instances: [instA, instB])
        XCTAssertEqual(initial.prefs.theme, .dark)

        let encoded = try initial.encodeData()
        let rawText = String(decoding: encoded, as: UTF8.self)
        XCTAssertTrue(rawText.contains("\"display_name\":null"))
        XCTAssertTrue(rawText.contains("\"alias\":null"))
        XCTAssertTrue(rawText.contains("\"mode\":null"))
        XCTAssertEqual(try InstanceRegistry.decode(data: encoded), initial)

        // Reject Tier 1 secret keys and duplicate pairing_ids.
        let leaked = rawText.replacingOccurrences(of: "\"alias\":null", with: "\"alias\":null,\"refresh_token\":\"secret\"")
        XCTAssertThrowsError(try InstanceRegistry.decode(data: Data(leaked.utf8)))
        let dup = InstanceRegistry(instances: [instA, instA])
        XCTAssertThrowsError(try InstanceRegistry.decode(data: try dup.encodeData()))

        // Simulate OS backup restore where pairingA's Keychain slot survived and pairingB's is absent.
        let credStore = InMemoryCredentialStore()
        try credStore.save(makeCredentials(pairingId: pairingA, origin: "https://a.example.com"))
        let regStore = try InMemoryRegistryStore(initial: initial)
        let transport = MockHTTPTransport { _ in throw HTTPTransportError.offline("offline") }
        let coordinator = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: credStore,
            registryStore: regStore,
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        let snapshot = try await coordinator.loadReconciledRegistry()
        XCTAssertEqual(snapshot.credentialPairingIds, [pairingA])
        XCTAssertEqual(snapshot.registry.instance(forPairingId: pairingA)?.offlineShell?.warmedUIVersion, "v1")
        XCTAssertEqual(snapshot.registry.instance(forPairingId: pairingA)?.queuedOutboxCount, 4)
        XCTAssertNil(snapshot.registry.instance(forPairingId: pairingB)?.offlineShell)
        XCTAssertEqual(snapshot.registry.instance(forPairingId: pairingB)?.queuedOutboxCount, 0)

        // Persisted back to Tier 2, and attempting to open pairingB fails closed with auth_required.
        XCTAssertNil(try regStore.load().instance(forPairingId: pairingB)?.offlineShell)
        let openPlan = try await coordinator.prepareOpen(
            pairingId: pairingB,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        )
        guard case let .fallback(reason, _, revoked) = openPlan else {
            return XCTFail("Expected fallback for missing Tier 1 slot")
        }
        XCTAssertEqual(reason, .authRequired)
        XCTAssertFalse(revoked)
        XCTAssertTrue(transport.requests.isEmpty)
    }

    // MARK: - Discovery, Pairing, Single-Flight Refresh, Session & Revocation

    func testDiscoveryFallbackSSOLegacyAndProtocolSkew() async throws {
        let helloData = makeHelloData(basePath: "/imp")
        let transport = MockHTTPTransport { req in
            if req.url.path.hasSuffix("/.well-known/impromptu") {
                return HTTPResponse(statusCode: 404)
            }
            if req.url.path.hasSuffix("/api/hello") {
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloData)
            }
            return HTTPResponse(statusCode: 404)
        }
        let client = ImpromptuAPIClient(transport: transport)
        let ok = await client.probeServer(rawBaseURL: "https://lab.example.com/imp/")
        guard case let .ok(baseURL, hs) = ok else {
            return XCTFail("Expected ok probe, got \(ok)")
        }
        XCTAssertEqual(baseURL, "https://lab.example.com/imp")
        XCTAssertEqual(hs.basePath, "/imp")
        XCTAssertEqual(transport.requests.first?.timeoutSeconds, 3.0)

        // SSO 302 redirect
        transport.setHandler { _ in
            HTTPResponse(statusCode: 302, headers: ["Location": "https://idp.example.com/login"])
        }
        let sso302 = await client.probeServer(rawBaseURL: "https://lab.example.com")
        XCTAssertEqual(sso302, .ssoRequired(baseURL: "https://lab.example.com", httpStatus: 302, location: "https://idp.example.com/login"))

        // SSO HTML login gate
        transport.setHandler { _ in
            HTTPResponse(statusCode: 200, headers: ["Content-Type": "text/html; charset=utf-8"], body: Data("<html>Login</html>".utf8))
        }
        let ssoHTML = await client.probeServer(rawBaseURL: "https://lab.example.com")
        XCTAssertEqual(ssoHTML, .ssoRequired(baseURL: "https://lab.example.com", httpStatus: 200, location: nil))

        // Pre-M1 legacy server (404/404 then /readyz 200)
        transport.setHandler { req in
            req.url.path == "/readyz"
                ? HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: Data("{\"ok\":true}".utf8))
                : HTTPResponse(statusCode: 404)
        }
        let legacy = await client.probeServer(rawBaseURL: "https://lab.example.com")
        XCTAssertEqual(legacy, .legacy(baseURL: "https://lab.example.com", httpStatus: 404))

        // Protocol skew [1, 1]
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 1, minProtocolVersion: 1), .compatible(negotiatedVersion: 1))
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 0, minProtocolVersion: 0), .serverTooOld)
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 2, minProtocolVersion: 2), .serverTooNew)
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 1, minProtocolVersion: 2), .invalidRange)
    }

    func testPairExchangeSavesTokensWithoutLeakingAndClassifiesErrors() async throws {
        let serverURL = try NormalizedServerURL.parse("https://lab.example.com", requireExplicitScheme: true)
        let tokenData = makeTokenPairData(access: "secret_acc", refresh: "secret_ref")
        let transport = MockHTTPTransport { _ in
            HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: tokenData)
        }
        let credStore = InMemoryCredentialStore()
        let coordinator = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: credStore,
            registryStore: try InMemoryRegistryStore(),
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        let result = try await coordinator.exchangePairing(
            pairingId: pairingA,
            serverURL: serverURL,
            expectedInstanceId: instanceA,
            code: "K7M4-P9Q2",
            deviceLabel: "iPhone"
        )
        let replyJSON = result.toJSONValue()
        XCTAssertNoThrow(try replyJSON.validate(rejectTier1Keys: true))
        let replyText = try replyJSON.encodeString()
        XCTAssertFalse(replyText.contains("secret_acc"))
        XCTAssertFalse(replyText.contains("secret_ref"))
        let saved = try credStore.load(pairingId: pairingA)
        XCTAssertEqual(saved?.accessToken, "secret_acc")
        XCTAssertEqual(saved?.refreshToken, "secret_ref")

        // Identity mismatch fails closed and never stores tokens for pairingB.
        do {
            _ = try await coordinator.exchangePairing(
                pairingId: pairingB,
                serverURL: serverURL,
                expectedInstanceId: "inst_other",
                code: "K7M4-P9Q2",
                deviceLabel: "iPhone"
            )
            XCTFail("Expected identity mismatch")
        } catch let err as PairExchangeError {
            XCTAssertEqual(err.code, .identityMismatch)
        }
        XCTAssertNil(try credStore.load(pairingId: pairingB))

        // Error classifications matching ui/src/device_auth.rs
        XCTAssertEqual(
            ImpromptuAPIClient.classifyPairHTTPError(status: 401, body: Data("{\"ok\":false,\"error\":\"pairing code expired\"}".utf8)),
            .codeExpired
        )
        XCTAssertEqual(
            ImpromptuAPIClient.classifyPairHTTPError(status: 401, body: Data("{\"ok\":false,\"error\":\"pairing code burned after too many failed attempts\"}".utf8)),
            .codeBurned
        )
        XCTAssertEqual(
            ImpromptuAPIClient.classifyPairHTTPError(status: 401, body: Data("{\"ok\":false,\"error\":\"pairing code already used\"}".utf8)),
            .codeBurned
        )
        XCTAssertEqual(
            ImpromptuAPIClient.classifyPairHTTPError(status: 401, body: Data("{\"ok\":false,\"error\":\"invalid or expired pairing code\"}".utf8)),
            .codeInvalid
        )
        XCTAssertEqual(
            ImpromptuAPIClient.classifyPairHTTPError(status: 429, body: Data()),
            .rateLimited
        )
    }

    func testSingleFlightTokenRotationCoalescesConcurrentCalls() async throws {
        let serverURL = try NormalizedServerURL.parse("https://lab.example.com", requireExplicitScheme: true)
        let calls = CounterBox()
        let rotatedData = makeTokenPairData(access: "acc_rot_1", refresh: "ref_rot_1")
        let transport = MockHTTPTransport { req in
            XCTAssertEqual(req.url.path, "/api/auth/token")
            calls.increment()
            try await Task.sleep(nanoseconds: 50_000_000)
            return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: rotatedData)
        }
        let credStore = InMemoryCredentialStore()
        try credStore.save(makeCredentials(pairingId: pairingA, accessExpiresAtMs: baseNowMs - 1_000))
        let coordinator = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: credStore,
            registryStore: try InMemoryRegistryStore(),
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        async let r1 = coordinator.refreshTokensSingleFlight(pairingId: pairingA, serverURL: serverURL, expectedInstanceId: instanceA)
        async let r2 = coordinator.refreshTokensSingleFlight(pairingId: pairingA, serverURL: serverURL, expectedInstanceId: instanceA)
        async let r3 = coordinator.refreshTokensSingleFlight(pairingId: pairingA, serverURL: serverURL, expectedInstanceId: instanceA)
        let results = try await [r1, r2, r3]

        XCTAssertEqual(calls.count, 1)
        XCTAssertEqual(credStore.saveCount(for: pairingA), 2) // 1 initial + 1 atomic rotation
        for item in results {
            XCTAssertEqual(item.accessToken, "acc_rot_1")
            XCTAssertEqual(item.refreshToken, "ref_rot_1")
        }
        let persisted = try credStore.load(pairingId: pairingA)
        XCTAssertEqual(persisted?.accessToken, "acc_rot_1")
        XCTAssertEqual(persisted?.refreshToken, "ref_rot_1")
    }

    func testOfflineExpiryVsOnline401ExpiryVsRevocation() async throws {
        let uuidA = try XCTUnwrap(UUID(uuidString: pairingA))
        let instA = try makeSavedInstance(pairingId: pairingA, warmedVersion: "v1_abc", queued: 5)

        // 1. Offline with expired access + refresh tokens: ZERO wipe, still cold-boots cached shell.
        let offlineTransport = MockHTTPTransport { _ in throw HTTPTransportError.offline("airplane mode") }
        let offlineCreds = InMemoryCredentialStore()
        try offlineCreds.save(makeCredentials(
            pairingId: pairingA,
            accessExpiresAtMs: baseNowMs - 10_000,
            refreshExpiresAtMs: baseNowMs - 1_000
        ))
        let offlineReg = try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [instA]))
        let offlinePart = MockPartitionManager()
        let offlineCoord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: offlineTransport),
            credentialStore: offlineCreds,
            registryStore: offlineReg,
            partitionManager: offlinePart,
            nowMs: { [baseNowMs] in baseNowMs }
        )

        do {
            _ = try await offlineCoord.ensureSession(pairingId: pairingA, forceRefresh: true)
            XCTFail("Expected offline error")
        } catch let err as AuthError {
            XCTAssertTrue(err.isTransientOrOffline)
        }
        XCTAssertTrue(offlinePart.events.isEmpty)
        XCTAssertEqual(try offlineCreds.load(pairingId: pairingA)?.refreshToken, "ref_0")
        XCTAssertEqual(try offlineReg.load().instance(forPairingId: pairingA)?.offlineShell?.warmedUIVersion, "v1_abc")

        let bootPlan = try await offlineCoord.prepareOpen(
            pairingId: pairingA,
            mode: .auto,
            route: try InstanceRoute(view: "chat", channel: "ops", thread: "t1"),
            environment: NetworkEnvironment(isSatisfied: false)
        )
        guard case let .openOffline(_, _, shellURL, expectedVer, timeout, _) = bootPlan else {
            return XCTFail("Expected offline boot, got \(bootPlan)")
        }
        XCTAssertEqual(shellURL.absoluteString, "https://lab.example.com/shell.html?v=v1_abc")
        XCTAssertEqual(expectedVer, "v1_abc")
        XCTAssertEqual(timeout, 5.0)

        // 2. Confirmed online 401 refresh expiry: clears ONLY HTTP cache + offline_shell, keeps IDB/outbox.
        let expTransport = MockHTTPTransport { _ in
            HTTPResponse(
                statusCode: 401,
                headers: ["Content-Type": "application/json"],
                body: Data("{\"ok\":false,\"error\":\"refresh token expired\"}".utf8)
            )
        }
        let expCreds = InMemoryCredentialStore()
        try expCreds.save(makeCredentials(pairingId: pairingA, accessExpiresAtMs: baseNowMs - 1_000))
        let expReg = try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [instA]))
        let expPart = MockPartitionManager()
        let expCoord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: expTransport),
            credentialStore: expCreds,
            registryStore: expReg,
            partitionManager: expPart,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        let expOutcome = try await expCoord.ensureSession(pairingId: pairingA, forceRefresh: true)
        guard case let .authExpired(expUpdated) = expOutcome else {
            return XCTFail("Expected authExpired, got \(expOutcome)")
        }
        XCTAssertEqual(expPart.events, [.clearHTTPCache(uuidA)])
        XCTAssertNil(expUpdated.instance(forPairingId: pairingA)?.offlineShell)
        XCTAssertEqual(expUpdated.instance(forPairingId: pairingA)?.queuedOutboxCount, 5)
        XCTAssertEqual(try expCreds.load(pairingId: pairingA)?.requiresRepair, true)

        // 3. Confirmed remote revocation: full atomic 3-tier wipe (detach -> remove -> delete Keychain -> remove row).
        let revTransport = MockHTTPTransport { _ in
            HTTPResponse(
                statusCode: 401,
                headers: ["Content-Type": "application/json"],
                body: Data("{\"ok\":false,\"error\":\"invalid refresh token\"}".utf8)
            )
        }
        let revCreds = InMemoryCredentialStore()
        try revCreds.save(makeCredentials(pairingId: pairingA, accessExpiresAtMs: baseNowMs - 1_000))
        let revReg = try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [instA]))
        let revPart = MockPartitionManager()
        let revCoord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: revTransport),
            credentialStore: revCreds,
            registryStore: revReg,
            partitionManager: revPart,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        let revOutcome = try await revCoord.ensureSession(pairingId: pairingA, forceRefresh: true)
        guard case let .revoked(revResult) = revOutcome else {
            return XCTFail("Expected revoked, got \(revOutcome)")
        }
        XCTAssertEqual(revPart.events, [.detach(pairingA), .removeStore(uuidA)])
        XCTAssertNil(try revCreds.load(pairingId: pairingA))
        XCTAssertTrue(revResult.registry.instances.isEmpty)
        XCTAssertNil(revResult.registry.activePairingId)
    }

    func testSessionCookieParsingAndSilentRefreshOn401() async throws {
        let serverURL = try NormalizedServerURL.parse("https://lab.example.com/imp", requireExplicitScheme: true)
        // Reject missing HttpOnly, missing Secure on HTTPS, wrong domain, and wrong path.
        XCTAssertNil(SessionCookie.parse(setCookieHeader: "imp_ui_session=abc; Path=/imp; Secure", serverURL: serverURL, fallbackExpiresAtMs: baseNowMs + 900_000, nowMs: baseNowMs))
        XCTAssertNil(SessionCookie.parse(setCookieHeader: "imp_ui_session=abc; HttpOnly; Path=/imp", serverURL: serverURL, fallbackExpiresAtMs: baseNowMs + 900_000, nowMs: baseNowMs))
        XCTAssertNil(SessionCookie.parse(setCookieHeader: "imp_ui_session=abc; HttpOnly; Secure; Path=/imp; Domain=evil.com", serverURL: serverURL, fallbackExpiresAtMs: baseNowMs + 900_000, nowMs: baseNowMs))
        XCTAssertNil(SessionCookie.parse(setCookieHeader: "imp_ui_session=abc; HttpOnly; Secure; Path=/", serverURL: serverURL, fallbackExpiresAtMs: baseNowMs + 900_000, nowMs: baseNowMs))

        // Comma-joined Set-Cookie with Expires date succeeds.
        let joined = "other=1; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Path=/, imp_ui_session=tok99; HttpOnly; SameSite=Lax; Path=/imp; Max-Age=900; Secure"
        let parsed = try XCTUnwrap(SessionCookie.parse(setCookieHeader: joined, serverURL: serverURL, fallbackExpiresAtMs: baseNowMs + 900_000, nowMs: baseNowMs))
        XCTAssertEqual(parsed.value, "tok99")
        XCTAssertEqual(parsed.path, "/imp")
        XCTAssertTrue(parsed.isHTTPOnly)
        XCTAssertTrue(parsed.isSecure)
        XCTAssertNotNil(parsed.makeHTTPCookie(nowMs: baseNowMs))

        // Session 401 triggers refresh then retries session with rotated access token.
        let rotated = makeTokenPairData(access: "acc_new", refresh: "ref_new")
        let sessionOK = makeSessionResponse(token: "sess_new", path: "/imp")
        let transport = MockHTTPTransport { req in
            if req.url.path == "/imp/api/auth/session" {
                if req.headers["Authorization"] == "Bearer acc_0" {
                    return HTTPResponse(statusCode: 401)
                }
                XCTAssertEqual(req.headers["Authorization"], "Bearer acc_new")
                return sessionOK
            }
            if req.url.path == "/imp/api/auth/token" {
                return HTTPResponse(statusCode: 200, body: rotated)
            }
            return HTTPResponse(statusCode: 404)
        }
        let inst = try makeSavedInstance(pairingId: pairingA, baseURL: "https://lab.example.com/imp")
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA, basePath: "/imp"))
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: creds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(instances: [inst])),
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )
        let outcome = try await coord.ensureSession(pairingId: pairingA)
        guard case let .refreshed(minted) = outcome else {
            return XCTFail("Expected refreshed session, got \(outcome)")
        }
        XCTAssertEqual(minted.cookie.value, "sess_new")

        // Second call within TTL stays valid without extra network traffic.
        let before = transport.requests.count
        let second = try await coord.ensureSession(pairingId: pairingA)
        guard case .stillValid = second else {
            return XCTFail("Expected stillValid")
        }
        XCTAssertEqual(transport.requests.count, before)
    }

    func testAtomicDisconnectWipeWithFallbackRetryAndOfflineSafety() async throws {
        let uuidA = try XCTUnwrap(UUID(uuidString: pairingA))
        let instA = try makeSavedInstance(pairingId: pairingA, baseURL: "https://a.example.com")
        let instB = try makeSavedInstance(pairingId: pairingB, baseURL: "https://b.example.com")
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA, origin: "https://a.example.com"))
        try creds.save(makeCredentials(pairingId: pairingB, origin: "https://b.example.com"))
        let reg = try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [instA, instB]))
        let part = MockPartitionManager(failRemoveCount: 1)
        let transport = MockHTTPTransport { req in
            XCTAssertEqual(req.method, .delete)
            XCTAssertEqual(req.url.path, "/api/auth/devices/dev_1")
            throw HTTPTransportError.offline("offline during revoke")
        }
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: creds,
            registryStore: reg,
            partitionManager: part,
            nowMs: { [baseNowMs] in baseNowMs }
        )

        let result = try await coord.disconnect(pairingId: pairingA)
        XCTAssertFalse(result.serverRevoked)
        XCTAssertTrue(result.usedFallbackWipe)
        XCTAssertTrue(result.storeRemoved)
        XCTAssertEqual(part.events, [
            .detach(pairingA),
            .removeStore(uuidA),
            .removeAllData(uuidA),
            .removeStore(uuidA),
        ])
        XCTAssertNil(try creds.load(pairingId: pairingA))
        XCTAssertNotNil(try creds.load(pairingId: pairingB))
        XCTAssertEqual(result.registry.instances.map(\.pairingId), [pairingB])
        XCTAssertEqual(result.registry.activePairingId, pairingB)
    }

    // MARK: - Bridge Envelope, Origin/Subframe, Rate-Limit & Gesture Guards

    func testFrameGuardsAndBridgeEnvelopeValidation() throws {
        let zoneAOrigin = WebOrigin(scheme: "capacitor", host: "localhost", port: nil)
        let zoneAURL = URL(string: "capacitor://localhost/index.html")
        XCTAssertNoThrow(try FrameGuard.verifyZoneA(FrameContext(isMainFrame: true, securityOrigin: zoneAOrigin, frameURL: zoneAURL, webViewURL: zoneAURL)))
        XCTAssertThrowsError(try FrameGuard.verifyZoneA(FrameContext(isMainFrame: false, securityOrigin: zoneAOrigin, frameURL: zoneAURL, webViewURL: zoneAURL)))
        XCTAssertThrowsError(try FrameGuard.verifyZoneA(FrameContext(isMainFrame: true, securityOrigin: WebOrigin(scheme: "https", host: "localhost", port: nil), frameURL: URL(string: "https://localhost/"), webViewURL: URL(string: "https://localhost/"))))

        let paired = try NormalizedServerURL.parse("https://lab.example.com/imp", requireExplicitScheme: true)
        let okURL = URL(string: "https://lab.example.com/imp/shell.html?v=v1")
        let okFrame = FrameContext(isMainFrame: true, securityOrigin: paired.origin, frameURL: okURL, webViewURL: okURL)
        XCTAssertNoThrow(try FrameGuard.verifyZoneB(okFrame, pairedServer: paired))

        // Subframe, /widget_frame, /api/frame/{cap}, sibling subpath, and off-origin all fail closed.
        XCTAssertThrowsError(try FrameGuard.verifyZoneB(FrameContext(isMainFrame: false, securityOrigin: paired.origin, frameURL: okURL, webViewURL: okURL), pairedServer: paired))
        for bad in [
            "https://lab.example.com/imp/widget_frame",
            "https://lab.example.com/imp/api/frame/cap_123",
            "https://lab.example.com/imp2/",
            "https://lab.example.com/",
            "https://lab.example.com/imp/%2e%2e/other",
            "https://evil.example.com/imp/",
            "http://lab.example.com/imp/",
        ] {
            let u = try XCTUnwrap(URL(string: bad))
            let ctx = FrameContext(isMainFrame: true, securityOrigin: WebOrigin.from(url: u) ?? paired.origin, frameURL: u, webViewURL: u)
            XCTAssertThrowsError(try FrameGuard.verifyZoneB(ctx, pairedServer: paired), "Should reject \(bad)")
            XCTAssertFalse(FrameGuard.allowsZoneBMainFrameNavigation(to: u, pairedServer: paired))
        }

        // Proto keys, Tier 1 keys, >64 KiB, and depth >16 rejected.
        for key in ["__proto__", "constructor", "prototype", "access_token", "refresh_token"] {
            let raw = Data("{\"v\":1,\"id\":\"1\",\"op\":\"registry.load\",\"args\":{\"\(key)\":1}}".utf8)
            XCTAssertThrowsError(try BridgeEnvelope.parse(data: raw), "Should reject \(key)")
        }
        let big = String(repeating: "a", count: ImpromptuConstants.maxEnvelopeBytes)
        XCTAssertThrowsError(try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"1\",\"op\":\"x\",\"args\":{\"s\":\"\(big)\"}}".utf8)))

        var nested = "1"
        for _ in 0..<18 { nested = "{\"a\":\(nested)}" }
        XCTAssertThrowsError(try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"1\",\"op\":\"x\",\"args\":\(nested)}".utf8)))

        // Cross-instance handles rejected on ImpHost; queued count clamped; warm bounds enforced.
        let cross = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"1\",\"op\":\"auth.getSessionState\",\"args\":{\"pairing_id\":\"\(pairingA)\"}}".utf8))
        XCTAssertThrowsError(try ImpHostRequest.decode(cross))

        let queued = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"2\",\"op\":\"offline.reportQueuedCount\",\"args\":{\"count\":99999}}".utf8))
        XCTAssertEqual(try ImpHostRequest.decode(queued), .offlineReportQueuedCount(count: 10_000))

        let badWarm = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"3\",\"op\":\"offline.reportWarm\",\"args\":{\"uiVersion\":\"v1\",\"assetManifestHash\":\"h1\",\"schemaVersion\":1,\"assetCount\":513,\"decodedBytes\":10}}".utf8))
        XCTAssertThrowsError(try ImpHostRequest.decode(badWarm))

        // Gesture gating, online gating, and rate limits.
        var gate = ImpHostGate(pairedServer: paired)
        let openBody: [String: Any] = ["v": 1, "id": "1", "op": "openExternal", "args": ["url": "https://example.org"]]
        XCTAssertThrowsError(try gate.authorize(frame: okFrame, body: openBody, now: 10, isOnline: true))
        gate.recordUserActivation(at: 10)
        XCTAssertNoThrow(try gate.authorize(frame: okFrame, body: openBody, now: 11, isOnline: true))
        // Transient activation is consumed after one call.
        XCTAssertThrowsError(try gate.authorize(frame: okFrame, body: openBody, now: 11.5, isOnline: true))

        let clearBody: [String: Any] = ["v": 1, "id": "2", "op": "offline.clearShellCache", "args": [String: Any]()]
        gate.recordUserActivation(at: 20)
        XCTAssertThrowsError(try gate.authorize(frame: okFrame, body: clearBody, now: 20.1, isOnline: false))
        XCTAssertNoThrow(try gate.authorize(frame: okFrame, body: clearBody, now: 20.2, isOnline: true))

        // Haptics capped at 10/s burst.
        let hapticBody: [String: Any] = ["v": 1, "id": "3", "op": "haptics.trigger", "args": ["kind": "light"]]
        for _ in 0..<10 {
            XCTAssertNoThrow(try gate.authorize(frame: okFrame, body: hapticBody, now: 30, isOnline: true))
        }
        XCTAssertThrowsError(try gate.authorize(frame: okFrame, body: hapticBody, now: 30, isOnline: true))
        XCTAssertNoThrow(try gate.authorize(frame: okFrame, body: hapticBody, now: 31, isOnline: true))

        // Zone A op decoding & external URL guard.
        let zaBad = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"4\",\"op\":\"system.openExternal\",\"args\":{\"url\":\"javascript:alert(1)\"}}".utf8))
        XCTAssertThrowsError(try ZoneARequest.decode(zaBad))
        let zaOpen = try BridgeEnvelope.parse(data: Data("{\"v\":1,\"id\":\"5\",\"op\":\"instance.open\",\"args\":{\"pairingId\":\"\(pairingA)\",\"mode\":\"offline\",\"route\":{\"view\":\"chat\"}}}".utf8))
        XCTAssertEqual(try ZoneARequest.decode(zaOpen), .instanceOpen(pairingId: pairingA, mode: .offline, route: try InstanceRoute(view: "chat")))
    }

    // MARK: - Cold Offline Boot State Machine, WarmPolicy, LRU & Zone A Assets

    func testOfflineBootStateMachineAndSingleAttemptLatch() throws {
        let serverURL = try NormalizedServerURL.parse("https://lab.example.com/imp", requireExplicitScheme: true)
        let shell = try OfflineShellState(
            warmedUIVersion: "v1_abc",
            assetManifestHash: "h1",
            schemaVersion: 1,
            warmedAtMs: baseNowMs,
            assetCount: 10,
            decodedBytes: 1024
        )
        let route = try InstanceRoute(view: "chat", channel: "main", thread: "m1")

        var sm = OfflineBootStateMachine()
        let start = sm.beginOfflineBoot(
            serverURL: serverURL,
            offlineShell: shell,
            hasValidCredentialSlot: true,
            credentialRequiresRepair: false,
            route: route
        )
        guard case let .loadCachedShell(url, expected, timeout) = start else {
            return XCTFail("Expected loadCachedShell")
        }
        XCTAssertEqual(url.absoluteString, "https://lab.example.com/imp/shell.html?v=v1_abc")
        XCTAssertEqual(expected, "v1_abc")
        XCTAssertEqual(timeout, 5.0)

        XCTAssertEqual(sm.didFinishNavigation(), .startReadyWatchdog(timeoutSeconds: 8.0))
        XCTAssertEqual(sm.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil), .revealReady(bufferedRoutes: [route]))
        // Post-ready lazy miss keeps Zone B alive.
        XCTAssertEqual(sm.handleShellState(status: .needsRewarm, uiVersion: nil, reason: .missingAsset), .markNeedsRewarm)
        // Post-ready process termination gets at most one cached reload.
        guard case .reloadCachedOnce = sm.webContentProcessDidTerminate(isOnline: false) else {
            return XCTFail("Expected single cached reload")
        }
        _ = sm.didFinishNavigation()
        _ = sm.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil)
        XCTAssertEqual(sm.webContentProcessDidTerminate(isOnline: false), .fallbackAndClearShell(.offlineProcessTerminated))
        XCTAssertTrue(sm.offlineBootFailed)

        // Second offline attempt while latched fails closed immediately (zero loops).
        XCTAssertEqual(
            sm.beginOfflineBoot(serverURL: serverURL, offlineShell: shell, hasValidCredentialSlot: true, credentialRequiresRepair: false),
            .fallback(.offlineBootLatched)
        )

        // Cleared only after online load or warm.
        _ = sm.markOnlineLoadSucceeded()
        XCTAssertFalse(sm.offlineBootFailed)

        // Version mismatch and subresource error and watchdogs all latch.
        _ = sm.beginOfflineBoot(serverURL: serverURL, offlineShell: shell, hasValidCredentialSlot: true, credentialRequiresRepair: false)
        XCTAssertEqual(sm.handleShellState(status: .ready, uiVersion: "v2_wrong", reason: nil), .fallbackAndClearShell(.offlineVersionMismatch))
        XCTAssertTrue(sm.offlineBootFailed)

        sm.markWarmSucceeded()
        _ = sm.beginOfflineBoot(serverURL: serverURL, offlineShell: shell, hasValidCredentialSlot: true, credentialRequiresRepair: false)
        XCTAssertEqual(sm.provisionalWatchdogFired(), .fallbackAndClearShell(.offlineWatchdogTimeout))

        sm.markWarmSucceeded()
        _ = sm.beginOfflineBoot(serverURL: serverURL, offlineShell: shell, hasValidCredentialSlot: true, credentialRequiresRepair: false)
        _ = sm.didFinishNavigation()
        XCTAssertEqual(sm.handleShellState(status: .failed, uiVersion: nil, reason: .missingAsset), .fallbackAndClearShell(.offlineSubresourceError))
        // Duplicate failure event after latch is a no-op.
        XCTAssertEqual(sm.readyWatchdogFired(), .none)
    }

    func testTLSFailureAndIdentityMismatchNeverBootOffline() async throws {
        let inst = try makeSavedInstance(pairingId: pairingA, warmedVersion: "v1_abc")
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA))
        let transport = MockHTTPTransport { _ in throw HTTPTransportError.tlsFailed("bad cert") }
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: creds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(instances: [inst])),
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )
        guard case let .fallback(tlsReason, _, _) = try await coord.prepareOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected TLS fallback")
        }
        XCTAssertEqual(tlsReason, .tlsFailed)

        let spoofed = makeHelloData(instanceId: "inst_spoofed")
        transport.setHandler { _ in HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: spoofed) }
        guard case let .fallback(idReason, _, _) = try await coord.prepareOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected identity mismatch fallback")
        }
        XCTAssertEqual(idReason, .identityMismatch)
        // Subsequent offline open stays blocked by Identity changed flag.
        guard case let .fallback(blockedReason, _, _) = try await coord.prepareOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: false)
        ) else {
            return XCTFail("Expected blocked offline fallback")
        }
        XCTAssertEqual(blockedReason, .identityMismatch)
    }

    func testWarmPolicyGatingAndLRUAndAssetResolver() throws {
        let shell = try OfflineShellState(
            warmedUIVersion: "v1",
            assetManifestHash: "h1",
            schemaVersion: 1,
            warmedAtMs: baseNowMs,
            assetCount: 5,
            decodedBytes: 500
        )
        let freshPolicy = WarmPolicyEvaluator.makePolicy(
            offlineShell: shell,
            environment: NetworkEnvironment(isSatisfied: true, availableStorageBytes: 500 * 1024 * 1024)
        )
        XCTAssertFalse(freshPolicy.lowStorage)
        XCTAssertEqual(
            WarmPolicyEvaluator.evaluate(policy: freshPolicy, targetUIVersion: "v1", isOnline: true, isForegroundActive: true, nowMs: baseNowMs + 60_000),
            .skip(.alreadyFresh)
        )
        XCTAssertEqual(
            WarmPolicyEvaluator.evaluate(policy: freshPolicy, targetUIVersion: "v2", isOnline: true, isForegroundActive: true, nowMs: baseNowMs + 60_000),
            .allow(maxConcurrency: 4, maxTransferBytes: 16 * 1024 * 1024)
        )
        XCTAssertEqual(
            WarmPolicyEvaluator.evaluate(policy: freshPolicy, targetUIVersion: "v2", isOnline: true, isForegroundActive: false, nowMs: baseNowMs + 60_000),
            .skip(.notForegroundActive)
        )

        let cellPolicy = WarmPolicyEvaluator.makePolicy(
            offlineShell: nil,
            environment: NetworkEnvironment(isSatisfied: true, isExpensive: true, isConstrained: true, availableStorageBytes: 100 * 1024 * 1024)
        )
        XCTAssertTrue(cellPolicy.lowStorage)
        XCTAssertEqual(
            WarmPolicyEvaluator.evaluate(policy: cellPolicy, targetUIVersion: "v2", isOnline: true, isForegroundActive: true, nowMs: baseNowMs),
            .skip(.lowStorage)
        )

        let constrainedPolicy = WarmPolicyEvaluator.makePolicy(
            offlineShell: nil,
            environment: NetworkEnvironment(isSatisfied: true, isExpensive: true, isConstrained: true, availableStorageBytes: 500 * 1024 * 1024)
        )
        XCTAssertEqual(
            WarmPolicyEvaluator.evaluate(policy: constrainedPolicy, targetUIVersion: "v2", isOnline: true, isForegroundActive: true, nowMs: baseNowMs),
            .skip(.constrainedLowDataMode)
        )
        XCTAssertEqual(
            WarmPolicyEvaluator.evaluate(policy: constrainedPolicy, targetUIVersion: "v2", isOnline: true, isForegroundActive: true, userInitiated: true, nowMs: baseNowMs),
            .allow(maxConcurrency: 2, maxTransferBytes: 16 * 1024 * 1024)
        )
        let expensiveOnly = WarmPolicyEvaluator.makePolicy(
            offlineShell: nil,
            environment: NetworkEnvironment(isSatisfied: true, isExpensive: true)
        )
        XCTAssertEqual(
            WarmPolicyEvaluator.evaluate(policy: expensiveOnly, targetUIVersion: "v2", isOnline: true, isForegroundActive: true, nowMs: baseNowMs),
            .allow(maxConcurrency: 2, maxTransferBytes: 8 * 1024 * 1024)
        )
        XCTAssertEqual(WarmPolicyEvaluator.failureBackoffMs(consecutiveFailures: 1), 30_000)
        XCTAssertEqual(WarmPolicyEvaluator.failureBackoffMs(consecutiveFailures: 20), 15 * 60 * 1_000)

        // LRU clamped to 1...2.
        var lru = LRUTracker<String>(capacity: 5)
        XCTAssertEqual(lru.capacity, 2)
        XCTAssertEqual(lru.touch("a"), [])
        XCTAssertEqual(lru.touch("b"), [])
        XCTAssertEqual(lru.touch("a"), [])
        XCTAssertEqual(lru.touch("c"), ["b"])
        XCTAssertEqual(lru.order, ["a", "c"])

        // Zone A asset resolver blocks traversal and serves index.html + JS MIME types.
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-ios-www-\(UUID().uuidString)")
        let www = tmp.appendingPathComponent("www")
        try FileManager.default.createDirectory(at: www, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }
        try Data("<!doctype html>".utf8).write(to: www.appendingPathComponent("index.html"))
        try Data("export {};".utf8).write(to: www.appendingPathComponent("app.js"))
        try Data("outside".utf8).write(to: tmp.appendingPathComponent("secret.txt"))
        try FileManager.default.createSymbolicLink(
            at: www.appendingPathComponent("escape.txt"),
            withDestinationURL: tmp.appendingPathComponent("secret.txt")
        )

        guard case let .success(indexAsset) = ZoneAAssetResolver.resolve(requestURL: try XCTUnwrap(URL(string: "capacitor://localhost/")), wwwRoot: www) else {
            return XCTFail("Expected index.html")
        }
        XCTAssertEqual(indexAsset.mimeType, "text/html; charset=utf-8")
        guard case let .success(jsAsset) = ZoneAAssetResolver.resolve(requestURL: try XCTUnwrap(URL(string: "capacitor://localhost/app.js")), wwwRoot: www) else {
            return XCTFail("Expected app.js")
        }
        XCTAssertEqual(jsAsset.mimeType, "text/javascript; charset=utf-8")
        XCTAssertEqual(
            ZoneAAssetResolver.resolve(requestURL: try XCTUnwrap(URL(string: "capacitor://localhost/../secret.txt")), wwwRoot: www),
            .failure(.forbiddenPath)
        )
        XCTAssertEqual(
            ZoneAAssetResolver.resolve(requestURL: try XCTUnwrap(URL(string: "capacitor://localhost/%2e%2e/secret.txt")), wwwRoot: www),
            .failure(.forbiddenPath)
        )
        XCTAssertEqual(
            ZoneAAssetResolver.resolve(requestURL: try XCTUnwrap(URL(string: "capacitor://localhost/escape.txt")), wwwRoot: www),
            .failure(.forbiddenPath)
        )
        XCTAssertEqual(
            ZoneAAssetResolver.resolve(requestURL: try XCTUnwrap(URL(string: "https://localhost/index.html")), wwwRoot: www),
            .failure(.invalidOrigin)
        )
    }
}
