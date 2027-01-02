import CryptoKit
import Foundation
import XCTest
@testable import ImpromptuIOSCore

private struct MockUIBundleFetcher: UIBundleFetching {
    let files: [String: Data]

    func fetchData(from url: URL) async throws -> Data {
        guard let data = files[url.absoluteString] else {
            throw UIBundleError.fetchFailed("404 \(url.absoluteString)")
        }
        return data
    }
}

private actor ConditionalMockUIBundleFetcher: UIBundleFetching {
    struct ManifestRequest: Equatable, Sendable {
        let url: String
        let ifNoneMatch: String?
    }

    enum ManifestStub: Sendable {
        case response(data: Data, etag: String?)
        case notModified
        case failure(String)
    }

    private var manifests: [String: ManifestStub] = [:]
    private var assets: [String: Data] = [:]
    private var recordedManifestRequests: [ManifestRequest] = []
    private var recordedAssetRequests: [String] = []
    private var holdNextManifest = false
    private var heldContinuations: [CheckedContinuation<Void, Never>] = []
    private var heldWaiters: [CheckedContinuation<Void, Never>] = []

    func setManifest(url: String, stub: ManifestStub) {
        manifests[url] = stub
    }

    func setAssets(baseURL: String, files: [String: Data]) {
        for (rel, data) in files {
            assets["\(baseURL)/\(rel)"] = data
        }
    }

    func manifestRequests() -> [ManifestRequest] {
        recordedManifestRequests
    }

    func assetRequests() -> [String] {
        recordedAssetRequests
    }

    func armManifestGate() {
        holdNextManifest = true
    }

    func waitUntilManifestHeld() async {
        if !heldContinuations.isEmpty { return }
        await withCheckedContinuation { continuation in
            heldWaiters.append(continuation)
        }
    }

    func releaseHeldManifests() {
        holdNextManifest = false
        let continuations = heldContinuations
        heldContinuations.removeAll()
        for continuation in continuations {
            continuation.resume()
        }
    }

    func fetchManifest(
        from url: URL,
        ifNoneMatch etag: String?
    ) async throws -> UIBundleManifestFetchResponse {
        recordedManifestRequests.append(ManifestRequest(url: url.absoluteString, ifNoneMatch: etag))
        if holdNextManifest {
            holdNextManifest = false
            await withCheckedContinuation { continuation in
                heldContinuations.append(continuation)
                let waiters = heldWaiters
                heldWaiters.removeAll()
                for waiter in waiters {
                    waiter.resume()
                }
            }
        }
        guard let stub = manifests[url.absoluteString] else {
            throw UIBundleError.fetchFailed("404 \(url.absoluteString)")
        }
        switch stub {
        case let .response(data, stubETag):
            if let etag, let stubETag, StoreWire.weakETagsMatch(etag, stubETag) {
                return .notModified
            }
            return .modified(data: data, etag: stubETag)
        case .notModified:
            return .notModified
        case let .failure(message):
            throw UIBundleError.fetchFailed(message)
        }
    }

    func fetchData(from url: URL) async throws -> Data {
        recordedAssetRequests.append(url.absoluteString)
        guard let data = assets[url.absoluteString] else {
            throw UIBundleError.fetchFailed("404 \(url.absoluteString)")
        }
        return data
    }
}

private final class UIBundleTestClock: @unchecked Sendable {
    private let lock = NSLock()
    private var currentMs: Int64

    init(_ initialMs: Int64) {
        self.currentMs = initialMs
    }

    func now() -> Int64 {
        lock.lock()
        defer { lock.unlock() }
        return currentMs
    }

    func set(_ value: Int64) {
        lock.lock()
        currentMs = value
        lock.unlock()
    }
}

@MainActor
private final class UIBundleTestWatchdogProbeState {
    var probeCountBeforeCommit = 0
    var readyTicks = 0
    var hungContinuation: CheckedContinuation<Bool, Never>?
}

@MainActor
private final class UIBundleTestWebViewState {
    var isActive: Bool
    var loadedVersion: String?
    var reloads: [String] = []
    var secondStarted = false
    var thirdStarted = false

    init(isActive: Bool, loadedVersion: String?) {
        self.isActive = isActive
        self.loadedVersion = loadedVersion
    }
}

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
        principal: String = "human:owner",
        access: String = "acc_1",
        refresh: String = "ref_1"
    ) -> Data {
        let iid = instanceId ?? instanceA
        let json = """
        {
          "device_id": "\(deviceId)",
          "instance_id": "\(iid)",
          "principal": "\(principal)",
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
        expiresIn: Int64 = 900,
        principal: String = "human:owner"
    ) -> HTTPResponse {
        let sec = secure ? "; Secure" : ""
        let body = """
        {
          "ok": true,
          "device_id": "dev_1",
          "principal": "\(principal)",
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
        queued: Int = 3,
        shellInstanceId: String? = nil,
        shellPrincipalHash: String? = nil
    ) throws -> SavedInstance {
        let shell: OfflineShellState? = try warmedVersion.map {
            try OfflineShellState(
                warmedUIVersion: $0,
                assetManifestHash: "hash_1234",
                schemaVersion: 2,
                warmedAtMs: baseNowMs - 1_000,
                assetCount: 42,
                decodedBytes: 1_048_576,
                needsRewarm: false,
                instanceId: shellInstanceId,
                principalHash: shellPrincipalHash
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

    func testTailscaleClassificationAndUnifiedWebPairingURI() throws {
        // Tailscale IPv6 ULA (fd7a:115c:a1e0::/48), CGNAT, and *.ts.net / *.beta.tailscale.net.
        let bareUla = try NormalizedServerURL.parse("fd7a:115c:a1e0::1")
        XCTAssertEqual(bareUla.baseURLString, "https://[fd7a:115c:a1e0::1]")
        XCTAssertTrue(bareUla.isTailscaleCGNAT)
        XCTAssertFalse(bareUla.isLocalNetworkHost)

        let fullUla = try NormalizedServerURL.parse("[FD7A:115C:A1E0:AB12:4843:CD96:6258:B240]:8443")
        XCTAssertTrue(fullUla.isTailscaleCGNAT)
        XCTAssertFalse(fullUla.isLocalNetworkHost)

        let expandedUla = try NormalizedServerURL.parse("https://[fd7a:115c:a1e0:0000:0000:0000:0000:0001]")
        XCTAssertTrue(expandedUla.isTailscaleCGNAT)
        XCTAssertFalse(expandedUla.isLocalNetworkHost)

        let betaDns = try NormalizedServerURL.parse("Box.Example.Beta.Tailscale.NET.")
        XCTAssertTrue(betaDns.isTailscaleDNS)
        XCTAssertFalse(betaDns.isLocalNetworkHost)

        let tsDnsDot = try NormalizedServerURL.parse("BOX.Tail1234.TS.NET.")
        XCTAssertTrue(tsDnsDot.isTailscaleDNS)

        for nonTs in ["https://ts.net", "https://notts.net", "https://evil-ts.net", "https://beta.tailscale.net", "https://evil-beta.tailscale.net"] {
            let parsed = try NormalizedServerURL.parse(nonTs)
            XCTAssertFalse(parsed.isTailscaleDNS, nonTs)
            XCTAssertFalse(parsed.isTailscaleCGNAT, nonTs)
        }

        for badHttp in [
            "http://100.64.0.1:7700",
            "http://[::ffff:100.64.0.1]:7700",
            "http://fd7a:115c:a1e0::1",
            "http://[fd7a:115c:a1e0::1]:7700",
            "http://[fd7a:115c:a1e0:ab12:4843:cd96:6258:b240]:7700",
            "http://box.tail1234.ts.net",
            "http://BOX.TAIL1234.TS.NET.",
            "http://box.example.beta.tailscale.net",
            "http://box.example.beta.tailscale.net.",
        ] {
            XCTAssertThrowsError(try NormalizedServerURL.parse(badHttp), badHttp) { err in
                XCTAssertEqual(err as? URLValidationError, .cleartextForbidden(isTailscale: true), badHttp)
            }
        }

        // Non-Tailscale ULA, link-local, and RFC 1918 IPv4-mapped remain local LAN.
        for lanHttp in [
            "http://[fd7a:115c:a1e1::1]:7700",
            "http://[fd00::1]:7700",
            "http://[fe80::1]:7700",
            "http://[::ffff:192.168.1.10]:7700",
        ] {
            let parsed = try NormalizedServerURL.parse(lanHttp)
            XCTAssertTrue(parsed.isLocalNetworkHost, lanHttp)
            XCTAssertFalse(parsed.isTailscaleCGNAT, lanHttp)
        }
        XCTAssertThrowsError(try NormalizedServerURL.parse("http://[::ffff:93.184.216.34]:7700")) { err in
            XCTAssertEqual(err as? URLValidationError, .cleartextForbidden(isTailscale: false))
        }

        // Unified https://<host>[:port][<base_path>]/pair#code=<secret> (http:// loopback only).
        let secret = "Zx9_Qw8-Er7Ty6Ui5Op4As"
        let validWeb: [(String, String, String)] = [
            ("https://box.tail1234.ts.net/pair#code=\(secret)", "https://box.tail1234.ts.net", secret),
            ("https://box.tail1234.ts.net/pair/#code=\(secret)", "https://box.tail1234.ts.net", secret),
            ("https://box.tail1234.ts.net/imp/pair#code=\(secret)", "https://box.tail1234.ts.net/imp", secret),
            ("https://box.tail1234.ts.net:8443/pair#code=\(secret)", "https://box.tail1234.ts.net:8443", secret),
            ("https://box.tail1234.ts.net/pair#code=k7m4p9q2", "https://box.tail1234.ts.net", "K7M4-P9Q2"),
            ("https://box.tail1234.ts.net/pair#code=K7M4-P9Q2", "https://box.tail1234.ts.net", "K7M4-P9Q2"),
            ("http://127.0.0.1:7700/pair#code=\(secret)", "http://127.0.0.1:7700", secret),
            ("http://localhost:7700/imp/pair#code=\(secret)", "http://localhost:7700/imp", secret),
            ("http://[::1]:7700/pair#code=\(secret)", "http://[::1]:7700", secret),
        ]
        for (uri, expectedBase, expectedCode) in validWeb {
            guard case let .pair(rawURI, serverURL, code, iid) = try ImpromptuURI.parse(uri) else {
                return XCTFail("Expected pair URI for \(expectedBase)")
            }
            XCTAssertEqual(rawURI, uri)
            XCTAssertEqual(serverURL.baseURLString, expectedBase)
            XCTAssertEqual(code, expectedCode)
            XCTAssertNil(iid)
        }

        let invalidWeb = [
            "https://box.tail1234.ts.net/pair?code=\(secret)",
            "https://box.tail1234.ts.net/pair?foo=1#code=\(secret)",
            "http://box.tail1234.ts.net/pair#code=\(secret)",
            "http://[fd7a:115c:a1e0::1]:7700/pair#code=\(secret)",
            "http://192.168.1.9:7700/pair#code=\(secret)",
            "https://alice:hunter2@box.tail1234.ts.net/pair#code=\(secret)",
            "https://@box.tail1234.ts.net/pair#code=\(secret)",
            "https://box.tail1234.ts.net/pair",
            "https://box.tail1234.ts.net/pair#code=",
            "https://box.tail1234.ts.net/pair#code=\(secret)&extra=1",
            "https://box.tail1234.ts.net/pair#code=\(secret)#dup",
            "https://box.tail1234.ts.net/pair#code=short",
            "https://box.tail1234.ts.net/pair#code=K7M4-P9QU",
            "https://box.tail1234.ts.net/notpair#code=\(secret)",
            "https://box.tail1234.ts.net/imp/../pair#code=\(secret)",
            "https://box.tail1234.ts.net/pair//#code=\(secret)",
            "https://box.tail1234.ts.net/pair#\(secret)",
        ]
        for bad in invalidWeb {
            XCTAssertThrowsError(try ImpromptuURI.parse(bad)) { err in
                let desc = String(describing: err)
                XCTAssertFalse(desc.contains(secret), "secret leaked in error")
                XCTAssertFalse(desc.contains("hunter2"), "password leaked in error")
            }
        }
    }

    func testServerURLHostValidationBoundariesAndErrorOrdering() throws {
        let secret = "Zx9_Qw8-Er7Ty6Ui5Op4As"
        let label63 = String(repeating: "a", count: 63)
        let label64 = String(repeating: "a", count: 64)
        let host253 = [
            String(repeating: "a", count: 63),
            String(repeating: "b", count: 63),
            String(repeating: "c", count: 63),
            String(repeating: "d", count: 61),
        ].joined(separator: ".")
        let host254 = [
            String(repeating: "a", count: 63),
            String(repeating: "b", count: 63),
            String(repeating: "c", count: 63),
            String(repeating: "d", count: 62),
        ].joined(separator: ".")
        XCTAssertEqual(host253.count, 253)
        XCTAssertEqual(host254.count, 254)

        let invalidExplicit = [
            "https://store.example.ts.net&iid=x",
            "https://store.example.ts.net&iid=\(instanceA)",
            "https://store.example.ts.net&code=\(secret)",
            "https://store.example.ts.net=1",
            "https://store.example.ts.net;a",
            "https://store.example.ts.net,b",
            "https://store.example.ts.net+c",
            "https://store.example.ts.net!d",
            "https://store.example.ts.net$e",
            "https://store.example.ts.net'f",
            "https://store.example.ts.net(g)",
            "https://store.example.ts.net*h",
            "https://store_a.example.ts.net",
            "https://store~a.example.ts.net",
            "http://bad&host",
            "https://store.example.ts.net%61",
            "https://store.example.ts.net%61:8443",
            "https://store.example.ts.net%26iid%3Dx",
            "https://store.example.ts.net%253A8443",
            "https://store.example.ts.net%3A8443",
            "https://store.example.ts.net%20",
            "https://store.example.ts.net%FF",
            "https://store.example.ts.net&iid=x:8443",
            "https://store.example.ts.net:8443&iid=x",
            "https://bücher.example",
            "https://\u{212A}.example.com",
            "https://example\u{3002}com",
            "https://exa\u{00A0}mple.com",
            "https://exa\u{0085}mple.com",
            "https://.",
            "https://..",
            "https://.example.com",
            "https://store.example.ts.net..",
            "https://a..b.example.com",
            "https://-bad.example.com",
            "https://bad-.example.com",
            "https://-",
            "https://\(label64).example.com",
            "https://\(host254)",
            "https://\(host254).",
            "https://999.999.999.999",
            "https://1.2.3.4.5",
            "https://12345",
            "https://0177.0.0.1",
            "https://127.1",
            "https://127.0.0.1.",
            "https://0x7f.0.0.1",
            "https://0x7f000001",
            "http://0x64400001",
            "https://127.0.0.0x1",
            "https://example.123",
            "https://example.0x1",
            "https://[fe80::1%25en0]",
            "https://[fe80::1%25en0]:7700",
            "https://[fe80::1",
            "https://fe80::1]",
            "https://[::1]extra",
            "https://[[::1]]",
            "https://a[b.example.com",
            "https://[127.0.0.1]",
            "https://[]",
            "https://[v1.fe80::a+en1]",
            "https://[fd7a:115c:a1e0::1::2]",
        ]
        for bad in invalidExplicit {
            XCTAssertThrowsError(try NormalizedServerURL.parse(bad, requireExplicitScheme: true), bad) { err in
                XCTAssertEqual(err as? URLValidationError, .invalidURL, bad)
                XCTAssertFalse(String(describing: err).contains(secret), "secret leaked in error")
            }
        }

        for badBare in [
            "store.example.ts.net&iid=x",
            "store.example.ts.net%61",
            "https%3A%2F%2Fstore.example.ts.net",
            "0177.0.0.1",
            "12345",
            ".",
            "..",
            "-bad.example.com",
        ] {
            XCTAssertThrowsError(try NormalizedServerURL.parse(badBare), badBare) { err in
                XCTAssertEqual(err as? URLValidationError, .invalidURL, badBare)
            }
        }

        for badCtrl in [
            "https://exa mple.com",
            "https://exa\tmple.com",
            "https://exa\u{0000}mple.com",
            "https://exa\u{007F}mple.com",
        ] {
            XCTAssertThrowsError(try NormalizedServerURL.parse(badCtrl, requireExplicitScheme: true), badCtrl) { err in
                XCTAssertEqual(err as? URLValidationError, .containsControlOrWhitespace)
            }
        }

        let validCases: [(raw: String, expectedBase: String, tsDNS: Bool, tsCGNAT: Bool, loopback: Bool, local: Bool)] = [
            ("Box.Tail1234.ts.net.", "https://box.tail1234.ts.net.", true, false, false, false),
            ("https://\(label63).example.com", "https://\(label63).example.com", false, false, false, false),
            ("https://\(host253)", "https://\(host253)", false, false, false, false),
            ("https://\(host253).", "https://\(host253).", false, false, false, false),
            ("https://xn--bcher-kva.example", "https://xn--bcher-kva.example", false, false, false, false),
            ("https://123.example.com", "https://123.example.com", false, false, false, false),
            ("https://0x1.example.com", "https://0x1.example.com", false, false, false, false),
            ("http://macbook:7700", "http://macbook:7700", false, false, false, true),
            ("http://localhost:7700", "http://localhost:7700", false, false, true, true),
            ("http://app.localhost:7700", "http://app.localhost:7700", false, false, true, true),
            ("http://nas.local:7700", "http://nas.local:7700", false, false, false, true),
            ("100.64.0.10", "https://100.64.0.10", false, true, false, false),
            ("http://192.168.1.20:7700", "http://192.168.1.20:7700", false, false, false, true),
            ("http://127.0.0.1:7700", "http://127.0.0.1:7700", false, false, true, true),
            ("::1", "https://[::1]", false, false, true, true),
            ("http://::1", "http://[::1]", false, false, true, true),
            ("https://[::1]:8443", "https://[::1]:8443", false, false, true, true),
            ("fd7a:115c:a1e0::1", "https://[fd7a:115c:a1e0::1]", false, true, false, false),
            ("http://[fe80::1]", "http://[fe80::1]", false, false, false, true),
            ("http://[fe80::1]:7700", "http://[fe80::1]:7700", false, false, false, true),
            ("http://[::ffff:192.168.1.10]", "http://[::ffff:192.168.1.10]", false, false, false, true),
            ("https://[::ffff:100.64.0.1]", "https://[::ffff:100.64.0.1]", false, true, false, false),
        ]
        for tc in validCases {
            let parsed = try NormalizedServerURL.parse(tc.raw)
            XCTAssertEqual(parsed.baseURLString, tc.expectedBase, tc.raw)
            XCTAssertEqual(parsed.isTailscaleDNS, tc.tsDNS, tc.raw)
            XCTAssertEqual(parsed.isTailscaleCGNAT, tc.tsCGNAT, tc.raw)
            XCTAssertEqual(parsed.isLoopbackHost, tc.loopback, tc.raw)
            XCTAssertEqual(parsed.isLocalNetworkHost, tc.local, tc.raw)
        }

        // Punycode and bracketed IPv6 preserve ASCII/canonical origins across round-trips and origin checks.
        for roundTripRaw in ["https://xn--bcher-kva.example/imp", "https://[::1]:8443/imp"] {
            let parsed = try NormalizedServerURL.parse(roundTripRaw, requireExplicitScheme: true)
            XCTAssertEqual(try NormalizedServerURL.parse(parsed.baseURLString, requireExplicitScheme: true), parsed)
            let entry = try XCTUnwrap(parsed.onlineEntryURL())
            XCTAssertEqual(WebOrigin.from(url: entry), parsed.origin, roundTripRaw)
            XCTAssertTrue(parsed.contains(entry), roundTripRaw)
            XCTAssertTrue(parsed.allowsImpHost(for: entry), roundTripRaw)
        }
        let coma = try NormalizedServerURL.parse("https://lab.example.coma", requireExplicitScheme: true)
        if let encodedComa = URL(string: "https://lab.example.com%61/") {
            XCTAssertFalse(coma.contains(encodedComa))
        }

        let orderedErrors: [(String, URLValidationError)] = [
            ("ftp://store.example.ts.net&iid=x", .unsupportedScheme("ftp")),
            ("https://user:pass@store.example.ts.net&iid=x", .userInfoForbidden),
            ("https://@store.example.ts.net&iid=x", .userInfoForbidden),
            ("https://", .missingHost),
            ("https://:7700", .missingHost),
            ("https://example.com:0", .invalidPort),
            ("https://example.com:65536", .invalidPort),
            ("https://store.example.ts.net&iid=x:0", .invalidPort),
            ("https://store.example.ts.net&iid=x:65536", .invalidPort),
            ("https://example.com?token=abc", .queryOrFragmentForbidden),
            ("https://example.com#frag", .queryOrFragmentForbidden),
            ("https://store.example.ts.net&iid=x?token=\(secret)", .queryOrFragmentForbidden),
            ("https://store.example.ts.net&iid=x#code=\(secret)", .queryOrFragmentForbidden),
            ("http://box.example.beta.tailscale.net.", .cleartextForbidden(isTailscale: true)),
            ("http://[::ffff:100.64.0.1]", .cleartextForbidden(isTailscale: true)),
        ]
        for (raw, expected) in orderedErrors {
            XCTAssertThrowsError(try NormalizedServerURL.parse(raw, requireExplicitScheme: true), raw) { err in
                XCTAssertEqual(err as? URLValidationError, expected, raw)
                XCTAssertFalse(String(describing: err).contains(secret), "secret leaked in error")
            }
        }

        for badPair in [
            "impromptu://pair#code=K7M4-P9Q2&store=https%3A%2F%2Fstore.example.ts.net%26iid%3D\(instanceA)",
            "impromptu://pair#code=\(secret)&store=https%3A%2F%2Fstore.example.ts.net%26code%3D\(secret)",
            "impromptu://pair#code=\(secret)&store=https%253A%252F%252Fstore.example.ts.net",
            "impromptu://pair#code=\(secret)&store=https%3A%2F%2Fstore.example.ts.net%253A8443",
            "impromptu://pair#code=\(secret)&store=https%3A%2F%2Fstore.example.ts.net%2561",
            "impromptu://pair#code=\(secret)&store=https%3A%2F%2Fstore.example.ts.net%2526iid%253Dx",
            "impromptu://pair?v=1&url=https%3A%2F%2Fstore.example.ts.net%26iid%3D\(instanceA)&code=\(secret)",
            "https://ui.example.ts.net/pair#code=\(secret)&store=https%3A%2F%2Fstore.example.ts.net%26iid%3D\(instanceA)",
            "https://store.example.ts.net&iid=x/pair#code=\(secret)",
        ] {
            XCTAssertThrowsError(try ImpromptuURI.parse(badPair), badPair) { err in
                let desc = String(describing: err)
                XCTAssertFalse(desc.contains(secret), "secret leaked in error")
                XCTAssertFalse(desc.contains("K7M4-P9Q2"), "short code leaked in error")
            }
        }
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

        // Protocol skew [1, 2]
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 1, minProtocolVersion: 1), .compatible(negotiatedVersion: 1))
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 2, minProtocolVersion: 1), .compatible(negotiatedVersion: 2))
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 2, minProtocolVersion: 2), .compatible(negotiatedVersion: 2))
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 0, minProtocolVersion: 0), .serverTooOld)
        XCTAssertEqual(ProtocolCompatibility.evaluate(protocolVersion: 3, minProtocolVersion: 3), .serverTooNew)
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

        // Error classifications matching clients/web/src/device_auth.rs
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

    func testDelayedRefreshReplyKeepsPairRotatedByNotificationExtension() async throws {
        let serverURL = try NormalizedServerURL.parse("https://lab.example.com", requireExplicitScheme: true)
        let credStore = InMemoryCredentialStore()
        try credStore.save(makeCredentials(pairingId: pairingA, accessExpiresAtMs: baseNowMs - 1_000))
        let staleReply = makeTokenPairData(access: "acc_stale", refresh: "ref_stale")
        let transport = MockHTTPTransport { [pairingA] _ in
            // While this reply is in flight the extension rotates and saves the shared slot.
            var newer = try XCTUnwrap(try credStore.load(pairingId: pairingA))
            newer.accessToken = "acc_extension"
            newer.refreshToken = "ref_extension"
            try credStore.save(newer)
            return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: staleReply)
        }
        let coordinator = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: credStore,
            registryStore: try InMemoryRegistryStore(),
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        let result = try await coordinator.refreshTokensSingleFlight(
            pairingId: pairingA,
            serverURL: serverURL,
            expectedInstanceId: instanceA
        )

        XCTAssertEqual(result.refreshToken, "ref_extension")
        XCTAssertEqual(try credStore.load(pairingId: pairingA)?.refreshToken, "ref_extension")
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

        // Cleartext LAN HTTP (including unqualified single-label hosts and *.localhost) accepts
        // non-Secure HttpOnly cookies and rejects Secure cookies that WKWebView would drop.
        for rawLAN in ["http://192.168.1.42:7700", "http://box.local:7700", "http://macbook:7700", "http://app.localhost:7700"] {
            let lanURL = try NormalizedServerURL.parse(rawLAN, requireExplicitScheme: true)
            XCTAssertNil(
                SessionCookie.parse(
                    setCookieHeader: "imp_ui_session=lan1; HttpOnly; SameSite=Lax; Path=/; Max-Age=900; Secure",
                    serverURL: lanURL,
                    fallbackExpiresAtMs: baseNowMs + 900_000,
                    nowMs: baseNowMs
                ),
                "expected Secure cookie to be rejected on \(rawLAN)"
            )
            let lanCookie = try XCTUnwrap(
                SessionCookie.parse(
                    setCookieHeader: "imp_ui_session=lan1; HttpOnly; SameSite=Lax; Path=/; Max-Age=900",
                    serverURL: lanURL,
                    fallbackExpiresAtMs: baseNowMs + 900_000,
                    nowMs: baseNowMs
                ),
                "expected non-Secure HttpOnly cookie to succeed on \(rawLAN)"
            )
            XCTAssertFalse(lanCookie.isSecure)
            XCTAssertTrue(lanCookie.isHTTPOnly)
            XCTAssertNotNil(lanCookie.makeHTTPCookie(nowMs: baseNowMs))
        }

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

        // Retired haptics.trigger op is rejected as unknown.
        let hapticBody: [String: Any] = ["v": 1, "id": "3", "op": "haptics.trigger", "args": ["kind": "light"]]
        XCTAssertThrowsError(try gate.authorize(frame: okFrame, body: hapticBody, now: 30, isOnline: true))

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

    // MARK: - Demo Mode & Live UI Hot-Reload (specs/mobile-native.md)

    func testDemoAndUIBundleZoneAEnvelopes() throws {
        let decode: (String, [String: Any]) throws -> ZoneARequest = { op, args in
            let env = try BridgeEnvelope.parse(body: ["v": 1, "id": "1", "op": op, "args": args])
            return try ZoneARequest.decode(env)
        }
        XCTAssertThrowsError(try decode("demo.open", [:]))
        XCTAssertThrowsError(try decode("demo.reset", [:]))
        XCTAssertThrowsError(try decode("demo.exit", [:]))
        XCTAssertEqual(try decode("uiBundle.status", [:]), .uiBundleStatus)
        XCTAssertEqual(try decode("uiBundle.check", [:]), .uiBundleCheck)
        XCTAssertEqual(try decode("uiBundle.check", ["manifestUrl": NSNull()]), .uiBundleCheck)
        XCTAssertThrowsError(try decode("uiBundle.check", ["manifestUrl": "https://imp.example.com/ui-bundle-manifest.json"]))
        XCTAssertThrowsError(try decode("uiBundle.check", ["manifestUrl": "http://imp.example.com/ui-bundle-manifest.json"]))
        XCTAssertEqual(try decode("uiBundle.apply", [:]), .uiBundleApply)
        XCTAssertEqual(try decode("uiBundle.setPinned", ["pinned": true]), .uiBundleSetPinned(pinned: true))
        XCTAssertEqual(try decode("uiBundle.reset", [:]), .uiBundleReset)
        XCTAssertEqual(try decode("switcher.setFullscreen", ["fullscreen": true]), .switcherSetFullscreen(fullscreen: true))
        XCTAssertEqual(try decode("switcher.setFullscreen", ["fullscreen": false]), .switcherSetFullscreen(fullscreen: false))
        XCTAssertThrowsError(try decode("switcher.setFullscreen", [:]))
    }

    func testSwitcherEmbedZoneBRequestDecoding() throws {
        func decode(_ json: String, demo: Bool = false) throws -> ImpHostRequest {
            let env = try BridgeEnvelope.parse(data: Data(json.utf8))
            return demo
                ? try ImpHostRequest.decode(env, capabilities: ImpromptuConstants.impHostDemoCapabilities, isDemoContext: true)
                : try ImpHostRequest.decode(env)
        }
        func setFrame(_ args: String) -> String {
            "{\"v\":1,\"id\":\"1\",\"op\":\"switcher.setFrame\",\"args\":\(args)}"
        }
        let shown = setFrame("{\"visible\":true,\"x\":0,\"y\":96,\"width\":390,\"height\":600,\"theme\":\"default\",\"scheme\":\"dark\",\"backgroundColor\":\"#101012\"}")
        XCTAssertEqual(try decode(shown), .switcherSetFrame(try SwitcherFrameSpec(
            visible: true, x: 0, y: 96, width: 390, height: 600,
            theme: "default", scheme: "dark", backgroundColor: "#101012"
        )))
        XCTAssertEqual(
            try decode(setFrame("{\"visible\":false}")),
            .switcherSetFrame(try SwitcherFrameSpec(visible: false))
        )
        XCTAssertThrowsError(try decode(setFrame("{\"visible\":true}")), "A visible frame needs coordinates")
        XCTAssertThrowsError(try decode(setFrame("{\"visible\":true,\"x\":-1,\"y\":0,\"width\":390,\"height\":600}")))
        XCTAssertThrowsError(try decode(setFrame("{\"visible\":true,\"x\":0,\"y\":0,\"width\":0,\"height\":600}")))
        XCTAssertThrowsError(try decode(shown, demo: true), "Demo hosts must not embed the trusted Servers view")

        for action in ["add", "settings", "refresh"] {
            let env = "{\"v\":1,\"id\":\"2\",\"op\":\"switcher.action\",\"args\":{\"action\":\"\(action)\"}}"
            XCTAssertEqual(try decode(env), .switcherAction(try XCTUnwrap(SwitcherHostAction(rawValue: action))))
        }
        XCTAssertThrowsError(try decode("{\"v\":1,\"id\":\"3\",\"op\":\"switcher.action\",\"args\":{\"action\":\"disconnect\"}}"))
    }

    func testSwitcherEmbedZoneAEventEncoding() {
        XCTAssertEqual(
            ZoneANativeEvent.switcherPresentation(
                embedded: true,
                activePairingId: "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA",
                theme: "default",
                scheme: "dark",
                backgroundColor: "#101012"
            ).toJSONValue(),
            .object([
                "type": .string("switcher_presentation"),
                "embedded": .bool(true),
                "activePairingId": .string("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"),
                "theme": .string("default"),
                "scheme": .string("dark"),
                "backgroundColor": .string("#101012"),
            ])
        )
        XCTAssertEqual(
            ZoneANativeEvent.switcherAction(action: "refresh").toJSONValue(),
            .object(["type": .string("switcher_action"), "action": .string("refresh")])
        )
    }

    func testSwitcherEmbedPolicyClampsAndRefusesUnusableFrames() throws {
        func resolve(_ x: Double, _ y: Double, _ w: Double, _ h: Double) throws -> SwitcherEmbedPolicy.Frame? {
            SwitcherEmbedPolicy.resolvedFrame(
                for: try SwitcherFrameSpec(visible: true, x: x, y: y, width: w, height: h),
                containerWidth: 390,
                containerHeight: 844
            )
        }
        XCTAssertEqual(try resolve(0, 96, 390, 660), .init(x: 0, y: 96, width: 390, height: 660))
        XCTAssertEqual(try resolve(0, 96, 2000, 2000), .init(x: 0, y: 96, width: 390, height: 748), "Clamped to the web view")
        XCTAssertNil(try resolve(0, 96, 120, 44), "A page must not expose a single trusted button")
        XCTAssertNil(try resolve(0, 800, 390, 600), "Too little of the frame is on screen")
        XCTAssertNil(try resolve(5000, 5000, 390, 600))
        XCTAssertNil(SwitcherEmbedPolicy.resolvedFrame(
            for: try SwitcherFrameSpec(visible: false), containerWidth: 390, containerHeight: 844
        ))

        let base = SwitcherEmbedPolicy.Frame(x: 0, y: 96, width: 390, height: 660)
        XCTAssertTrue(SwitcherEmbedPolicy.needsInteractionGuard(from: nil, to: base))
        XCTAssertFalse(SwitcherEmbedPolicy.needsInteractionGuard(from: base, to: .init(x: 0, y: 104, width: 390, height: 652)))
        XCTAssertTrue(SwitcherEmbedPolicy.needsInteractionGuard(from: base, to: .init(x: 0, y: 300, width: 390, height: 456)))
    }

    #if DEBUG
    func testDebugLiveHostConfigResolution() {
        XCTAssertNil(DebugLiveHostConfig.resolve(environment: [:], arguments: ["Impromptu"]))
        XCTAssertNil(DebugLiveHostConfig.resolve(environment: ["IMP_DEV_LIVE_URL": "   "], arguments: ["Impromptu"]))

        let fromEnv = DebugLiveHostConfig.resolve(
            environment: ["IMP_DEV_LIVE_URL": "http://macbook.local:7700/"],
            arguments: ["Impromptu"]
        )
        XCTAssertEqual(fromEnv?.baseURLString, "http://macbook.local:7700")
        XCTAssertEqual(fromEnv.flatMap(DebugLiveHostConfig.entryURL)?.absoluteString, "http://macbook.local:7700/")

        let fromArg = DebugLiveHostConfig.resolve(
            environment: ["IMP_DEV_LIVE_URL": "http://127.0.0.1:7700"],
            arguments: ["Impromptu", "--live-url", "https://dev.example.ts.net/sub/"]
        )
        XCTAssertEqual(fromArg?.baseURLString, "https://dev.example.ts.net/sub")
        XCTAssertEqual(fromArg.flatMap(DebugLiveHostConfig.entryURL)?.absoluteString, "https://dev.example.ts.net/sub/")

        let fromEqArg = DebugLiveHostConfig.resolve(
            environment: [:],
            arguments: ["Impromptu", "--live-url=http://192.168.1.42:7700"]
        )
        XCTAssertEqual(fromEqArg?.baseURLString, "http://192.168.1.42:7700")

        // Explicit missing or invalid --live-url fails closed without falling back to env.
        XCTAssertNil(DebugLiveHostConfig.resolve(
            environment: ["IMP_DEV_LIVE_URL": "http://127.0.0.1:7700"],
            arguments: ["Impromptu", "--live-url"]
        ))
        XCTAssertNil(DebugLiveHostConfig.resolve(
            environment: ["IMP_DEV_LIVE_URL": "http://127.0.0.1:7700"],
            arguments: ["Impromptu", "--live-url", "javascript:alert(1)"]
        ))

        for rejected in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "impromptu://pair?v=1",
            "macbook.local:7700",
            "http://user:pass@127.0.0.1:7700",
            "http://127.0.0.1:7700/?token=secret",
            "http://127.0.0.1:7700/#frag",
            "http://127.0.0.1:7700/../etc",
            "http://example.com:7700",
            "http://100.64.0.1:7700",
            "http://dev.example.ts.net:7700",
        ] {
            XCTAssertNil(
                DebugLiveHostConfig.resolve(environment: ["IMP_DEV_LIVE_URL": rejected], arguments: ["Impromptu"]),
                "Expected DebugLiveHostConfig to reject \(rejected)"
            )
        }
    }
    #endif

    func testUIBundleHotReloadAllowlistSignaturesAtomicSwapAndRollback() async throws {
        // Apple Guideline 2.5.2 allowlist rejects native binaries, WASM, scripts, and traversal.
        XCTAssertTrue(UIBundleManifest.isAllowedPath("ui/dist/theme.css"))
        XCTAssertTrue(UIBundleManifest.isAllowedPath("plugins/swarm/ui/dist/feed.js"))
        XCTAssertTrue(UIBundleManifest.isAllowedPath("plugins/swarm/plugin.toml"))
        XCTAssertTrue(UIBundleManifest.isAllowedPath("www/index.html"))
        XCTAssertTrue(UIBundleManifest.isAllowedPath("www/zone-a/app.js"))
        XCTAssertTrue(UIBundleManifest.isAllowedPath("www/zone-a/zone_a.css"))
        XCTAssertTrue(UIBundleManifest.isAllowedPath("www/assets/d611ba00b69c0092/ui/theme.css"))
        XCTAssertTrue(UIBundleManifest.isAllowedPath("www/sync_manifest.json"))
        for bad in [
            "../ui/dist/theme.css",
            "ui/dist/.hidden.js",
            "ui/dist/payload.wasm",
            "ui/dist/libfoo.dylib",
            "ui/dist/run.sh",
            "www",
            "www/",
            "www/../ui/dist/theme.css",
            "www/.hidden.js",
            "www/zone-a/payload.wasm",
            "www/zone-a/run.sh",
            "www/zone-a/app.js.map",
            "www/plugin.toml",
            "www/app%2ejs",
            "plugins/swarm/bin/plugin",
            "clients/mobile/dist/main.js",
        ] {
            XCTAssertFalse(UIBundleManifest.isAllowedPath(bad), "Expected disallowed: \(bad)")
        }

        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()

        func makePack(version: String, css: String, minApp: String = "0.0.1", sign: Bool = true) throws -> (Data, [String: Data]) {
            try Self.makeTestUIBundlePack(
                version: version,
                css: css,
                minApp: minApp,
                signingKey: sign ? signingKey : nil
            )
        }

        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-ios-uib-\(UUID().uuidString)")
        let bundled = tmp.appendingPathComponent("bundled", isDirectory: true)
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        try FileManager.default.createDirectory(at: bundled.appendingPathComponent("ui/dist"), withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let (bMan, bFiles) = try makePack(version: "v1-bundled", css: ":root{--demo:1;}", sign: false)
        try bMan.write(to: bundled.appendingPathComponent("ui-bundle-manifest.json"))
        for (rel, data) in bFiles { try data.write(to: bundled.appendingPathComponent(rel)) }

        let (v2Man, v2Files) = try makePack(version: "v2-live", css: ":root{--demo:2;}")
        let (v3Man, v3Files) = try makePack(version: "v3-badboot", css: ":root{--demo:3;}")
        let (tamperedMan, tamperedFiles) = try makePack(version: "v4-tampered", css: ":root{--demo:4;}")
        let (unsignedMan, unsignedFiles) = try makePack(version: "v5-unsigned", css: ":root{--demo:5;}", sign: false)

        var routes: [String: Data] = [
            "https://imp.example.com/v2/ui-bundle-manifest.json": v2Man,
            "https://imp.example.com/v3/ui-bundle-manifest.json": v3Man,
            "https://imp.example.com/v4/ui-bundle-manifest.json": tamperedMan,
            "https://imp.example.com/v5/ui-bundle-manifest.json": unsignedMan,
        ]
        for (rel, data) in v2Files { routes["https://imp.example.com/v2/\(rel)"] = data }
        for (rel, data) in v3Files { routes["https://imp.example.com/v3/\(rel)"] = data }
        for (rel, data) in tamperedFiles {
            routes["https://imp.example.com/v4/\(rel)"] = rel.hasSuffix(".css") ? Data(":root{--demo:999;}".utf8) : data
        }
        for (rel, data) in unsignedFiles { routes["https://imp.example.com/v5/\(rel)"] = data }

        let mgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: "https://imp.example.com/ui-bundle-manifest.json",
            fetcher: MockUIBundleFetcher(files: routes)
        )
        let initStatus = try await mgr.prepare()
        XCTAssertEqual(initStatus.activeSource, .bundled)
        XCTAssertEqual(initStatus.activeVersion, "v1-bundled")

        // Unsigned and SHA-256-tampered bundles fail closed without touching active pointer.
        let rUnsigned = await mgr.checkAndApply(manifestURL: "https://imp.example.com/v5/ui-bundle-manifest.json")
        XCTAssertEqual(rUnsigned.outcome, .rejected)
        XCTAssertEqual(rUnsigned.status.activeVersion, "v1-bundled")
        let rTampered = await mgr.checkAndApply(manifestURL: "https://imp.example.com/v4/ui-bundle-manifest.json")
        XCTAssertEqual(rTampered.outcome, .rejected)
        XCTAssertEqual(rTampered.status.activeVersion, "v1-bundled")

        // Signed v2 stages, verifies, activates, and commits after boot-ready handshake.
        let rV2 = await mgr.checkAndApply(manifestURL: "https://imp.example.com/v2/ui-bundle-manifest.json")
        XCTAssertEqual(rV2.outcome, .updated)
        XCTAssertEqual(rV2.status.activeSource, .hotReload)
        XCTAssertEqual(rV2.status.activeVersion, "v2-live")
        _ = try await mgr.confirmBootReady(uiVersion: "v2-live")

        // Signed v3 activates, fails 5s boot handshake -> rolls back to v2-live and quarantines v3.
        let rV3 = await mgr.checkAndApply(manifestURL: "https://imp.example.com/v3/ui-bundle-manifest.json")
        XCTAssertEqual(rV3.outcome, .updated)
        let rolled = try await mgr.rollback(reason: "5s boot timeout")
        XCTAssertEqual(rolled.activeSource, .hotReload)
        XCTAssertEqual(rolled.activeVersion, "v2-live")
        let rV3Retry = await mgr.checkAndApply(manifestURL: "https://imp.example.com/v3/ui-bundle-manifest.json")
        XCTAssertEqual(rV3Retry.outcome, .rejected)

        // Two consecutive unconfirmed updates while Demo is closed must NOT clobber or prune
        // the boot-confirmed `previousVersion` ("v2-live"), and a manifest pointing back to
        // `bundledVersion` ("v1-bundled") must NOT wipe `quarantinedVersions`.
        let (v6Man, v6Files) = try makePack(version: "v6-unconfirmed", css: ":root{--demo:6;}")
        let (v7Man, v7Files) = try makePack(version: "v7-unconfirmed", css: ":root{--demo:7;}")
        let (bSignedMan, _) = try makePack(version: "v1-bundled", css: ":root{--demo:1;}")
        var lkgRoutes = routes
        lkgRoutes["https://imp.example.com/v6/ui-bundle-manifest.json"] = v6Man
        lkgRoutes["https://imp.example.com/v7/ui-bundle-manifest.json"] = v7Man
        lkgRoutes["https://imp.example.com/v1/ui-bundle-manifest.json"] = bSignedMan
        for (rel, data) in v6Files { lkgRoutes["https://imp.example.com/v6/\(rel)"] = data }
        for (rel, data) in v7Files { lkgRoutes["https://imp.example.com/v7/\(rel)"] = data }
        let mgrLkg = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: "https://imp.example.com/ui-bundle-manifest.json",
            fetcher: MockUIBundleFetcher(files: lkgRoutes)
        )
        let rV6 = await mgrLkg.checkAndApply(manifestURL: "https://imp.example.com/v6/ui-bundle-manifest.json")
        XCTAssertEqual(rV6.outcome, .updated)
        let rV7 = await mgrLkg.checkAndApply(manifestURL: "https://imp.example.com/v7/ui-bundle-manifest.json")
        XCTAssertEqual(rV7.outcome, .updated)
        let rolledToConfirmed = try await mgrLkg.rollback(reason: "v7 failed boot")
        XCTAssertEqual(rolledToConfirmed.activeSource, .hotReload)
        XCTAssertEqual(rolledToConfirmed.activeVersion, "v2-live")
        let rBackToBundled = await mgrLkg.checkAndApply(manifestURL: "https://imp.example.com/v1/ui-bundle-manifest.json")
        XCTAssertEqual(rBackToBundled.outcome, .updated)
        XCTAssertEqual(rBackToBundled.status.activeSource, .bundled)
        XCTAssertEqual(rBackToBundled.status.activeVersion, "v1-bundled")
        // v3-badboot and v7-unconfirmed stay quarantined across remote bundled rollback.
        let rV3StillQuarantined = await mgrLkg.checkAndApply(manifestURL: "https://imp.example.com/v3/ui-bundle-manifest.json")
        XCTAssertEqual(rV3StillQuarantined.outcome, .rejected)
        let rV7StillQuarantined = await mgrLkg.checkAndApply(manifestURL: "https://imp.example.com/v7/ui-bundle-manifest.json")
        XCTAssertEqual(rV7StillQuarantined.outcome, .rejected)

        // Pin + reset return cleanly to app-bundled UI.
        let pinned = try await mgrLkg.setPinnedToBundled(true)
        XCTAssertEqual(pinned.activeSource, .bundled)
        XCTAssertEqual(pinned.activeVersion, "v1-bundled")
        XCTAssertTrue(pinned.pinnedToBundled)
        _ = try await mgrLkg.setPinnedToBundled(false)
        let reset = try await mgrLkg.resetToBundled()
        XCTAssertEqual(reset.activeSource, .bundled)
        XCTAssertEqual(reset.activeVersion, "v1-bundled")

        // Pre-staged update with `armBootWatchdog: false` (Demo closed) survives an
        // unrelated app restart without false quarantine, then quarantines once
        // `beginBootAttempt(uiVersion:)` arms the watchdog and a crash interrupts boot.
        let rV2Prestaged = await mgrLkg.checkAndApply(
            manifestURL: "https://imp.example.com/v2/ui-bundle-manifest.json",
            armBootWatchdog: false
        )
        XCTAssertEqual(rV2Prestaged.outcome, .updated)
        let restartedBeforeDemo = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: "https://imp.example.com/ui-bundle-manifest.json",
            fetcher: MockUIBundleFetcher(files: routes)
        )
        let stillStaged = try await restartedBeforeDemo.prepare()
        XCTAssertEqual(stillStaged.activeSource, .hotReload)
        XCTAssertEqual(stillStaged.activeVersion, "v2-live")
        let rV2Repeat = await restartedBeforeDemo.checkAndApply(
            manifestURL: "https://imp.example.com/v2/ui-bundle-manifest.json",
            armBootWatchdog: false
        )
        XCTAssertEqual(rV2Repeat.outcome, .upToDate)
        try await restartedBeforeDemo.beginBootAttempt(uiVersion: "v2-live")
        let restarted = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: "https://imp.example.com/ui-bundle-manifest.json",
            fetcher: MockUIBundleFetcher(files: routes)
        )
        let recovered = try await restarted.prepare()
        XCTAssertEqual(recovered.activeSource, .bundled)
        XCTAssertEqual(recovered.activeVersion, "v1-bundled")
        let rV2AfterCrash = await restarted.checkAndApply(manifestURL: "https://imp.example.com/v2/ui-bundle-manifest.json")
        XCTAssertEqual(rV2AfterCrash.outcome, .rejected)
    }

    func testUIBundleFetcherRedirectGuardBlocksSchemeDowngradeAndCrossOrigin() throws {
        let base = try XCTUnwrap(URL(string: "https://imp.example.com/ui-bundle-manifest.json"))
        // Same-origin HTTPS redirects (including explicit :443) are permitted.
        XCTAssertTrue(URLSessionUIBundleFetcher.isSameAllowedOrigin(
            try XCTUnwrap(URL(string: "https://imp.example.com/releases/v2/ui-bundle-manifest.json")),
            as: base
        ))
        XCTAssertTrue(URLSessionUIBundleFetcher.isSameAllowedOrigin(
            try XCTUnwrap(URL(string: "https://IMP.EXAMPLE.COM:443/ui/dist/theme.css")),
            as: base
        ))
        // Scheme downgrades (including local LAN/loopback under NSAllowsLocalNetworking),
        // cross-host, cross-port, and credentialed redirects all fail closed.
        for forbidden in [
            "http://imp.example.com/ui-bundle-manifest.json",
            "http://127.0.0.1:8765/ui-bundle-manifest.json",
            "http://192.168.1.10/ui-bundle-manifest.json",
            "https://evil.example.com/ui-bundle-manifest.json",
            "https://imp.example.com:8443/ui-bundle-manifest.json",
            "https://user@imp.example.com/ui-bundle-manifest.json",
            "file:///etc/passwd",
        ] {
            let target = try XCTUnwrap(URL(string: forbidden))
            XCTAssertFalse(
                URLSessionUIBundleFetcher.isSameAllowedOrigin(target, as: base),
                "Expected redirect guard to reject \(forbidden)"
            )
        }
        // Loopback dev origin stays locked to its exact loopback port.
        let loop = try XCTUnwrap(URL(string: "http://127.0.0.1:8765/ui-bundle-manifest.json"))
        XCTAssertTrue(URLSessionUIBundleFetcher.isSameAllowedOrigin(
            try XCTUnwrap(URL(string: "http://127.0.0.1:8765/ui/dist/theme.css")),
            as: loop
        ))
        XCTAssertFalse(URLSessionUIBundleFetcher.isSameAllowedOrigin(
            try XCTUnwrap(URL(string: "http://127.0.0.1:9999/ui/dist/theme.css")),
            as: loop
        ))
    }

    private static func makeTestUIBundlePack(
        version: String,
        css: String,
        minApp: String = "0.0.1",
        signingKey: Curve25519.Signing.PrivateKey?,
        extraFiles: [String: Data] = [:]
    ) throws -> (Data, [String: Data]) {
        let cssData = Data(css.utf8)
        let cssSHA = UIBundleManifest.sha256Hex(cssData)
        let cssSHA16 = String(cssSHA.prefix(16))
        let cssMime = "text/css; charset=utf-8"
        var hasher = SHA256()
        let record = "ui/theme.css\0\(cssSHA)\0\(cssSHA16)\0\(cssData.count)\0\(cssData.count)\0\(cssMime)\n"
        hasher.update(data: Data(record.utf8))
        let amHash = hasher.finalize().prefix(8).map { String(format: "%02x", $0) }.joined()
        let amJSON = """
        {"schema_version":1,"asset_manifest_hash":"\(amHash)","ui_version":"\(amHash)","assets":{"ui/theme.css":{"bytes":\(cssData.count),"gzip_bytes":\(cssData.count),"mime":"\(cssMime)","sha16":"\(cssSHA16)","sha256":"\(cssSHA)"}}}
        """
        let amData = Data(amJSON.utf8)
        var payloads: [String: Data] = [
            "ui/dist/asset_manifest.json": amData,
            "ui/dist/theme.css": cssData,
        ]
        for (rel, data) in extraFiles {
            payloads[rel] = data
        }
        var files: [String: UIBundleFileEntry] = [:]
        for (rel, data) in payloads {
            files[rel] = UIBundleFileEntry(
                bytes: UInt64(data.count),
                sha256: UIBundleManifest.sha256Hex(data)
            )
        }
        let unsigned = UIBundleManifest(
            schemaVersion: 1,
            uiVersion: version,
            minAppVersion: minApp,
            assetManifestHash: amHash,
            files: files,
            plugins: [:],
            keyId: signingKey != nil ? "test-key" : nil,
            signature: nil
        )
        let sigHex: String?
        if let signingKey {
            let sig = try signingKey.signature(for: unsigned.canonicalSigningPayload())
            sigHex = sig.map { String(format: "%02x", $0) }.joined()
        } else {
            sigHex = nil
        }
        let finalManifest = UIBundleManifest(
            schemaVersion: 1,
            uiVersion: version,
            minAppVersion: minApp,
            assetManifestHash: amHash,
            files: files,
            plugins: [:],
            keyId: unsigned.keyId,
            signature: sigHex
        )
        let enc = JSONEncoder()
        enc.outputFormatting = [.sortedKeys]
        let manifestBytes = try enc.encode(finalManifest)
        return (manifestBytes, payloads)
    }

    func testUIBundleFetcherConditionalETagRequestAndResponseHandling() throws {
        XCTAssertEqual(URLSessionUIBundleFetcher.sanitizeETag("  \"abc-123\"  "), "\"abc-123\"")
        XCTAssertEqual(URLSessionUIBundleFetcher.sanitizeETag("W/\"abc-123\""), "W/\"abc-123\"")
        XCTAssertNil(URLSessionUIBundleFetcher.sanitizeETag(nil))
        XCTAssertNil(URLSessionUIBundleFetcher.sanitizeETag(""))
        XCTAssertNil(URLSessionUIBundleFetcher.sanitizeETag("unquoted-etag"))
        XCTAssertNil(URLSessionUIBundleFetcher.sanitizeETag("\"a\"b\""))
        XCTAssertNil(URLSessionUIBundleFetcher.sanitizeETag("\"abc\r\nX-Injected: 1\""))
        XCTAssertNil(URLSessionUIBundleFetcher.sanitizeETag("\"abc\"\r\n"))
        let oversized = "\"" + String(repeating: "a", count: ImpromptuConstants.maxUIBundleETagBytes) + "\""
        XCTAssertNil(URLSessionUIBundleFetcher.sanitizeETag(oversized))

        let url = try XCTUnwrap(URL(string: "https://imp.example.com/ui-bundle/ui-bundle-manifest.json"))
        let (condReq, sentETag) = try URLSessionUIBundleFetcher.makeGETRequest(
            url: url,
            ifNoneMatch: " W/\"6771-1\" "
        )
        XCTAssertEqual(condReq.httpMethod, "GET")
        XCTAssertEqual(condReq.cachePolicy, .reloadIgnoringLocalCacheData)
        XCTAssertEqual(sentETag, "W/\"6771-1\"")
        XCTAssertEqual(condReq.value(forHTTPHeaderField: "If-None-Match"), "W/\"6771-1\"")

        let (plainReq, droppedETag) = try URLSessionUIBundleFetcher.makeGETRequest(
            url: url,
            ifNoneMatch: "bad\r\netag"
        )
        XCTAssertNil(droppedETag)
        XCTAssertNil(plainReq.value(forHTTPHeaderField: "If-None-Match"))

        let payload = Data("{}".utf8)
        let okResp = try XCTUnwrap(HTTPURLResponse(
            url: url,
            statusCode: 200,
            httpVersion: "HTTP/1.1",
            headerFields: ["ETag": "\"6771-1\""]
        ))
        XCTAssertEqual(
            try URLSessionUIBundleFetcher.interpretManifestResponse(
                data: payload,
                response: okResp,
                requestURL: url,
                sentETag: nil
            ),
            .modified(data: payload, etag: "\"6771-1\"")
        )

        // 304 Not Modified succeeds with matching weak/strong ETag or omitted ETag on the same origin.
        for headers: [String: String] in [["ETag": "\"6771-1\""], ["ETag": "W/\"6771-1\""], [:]] {
            let resp304 = try XCTUnwrap(HTTPURLResponse(
                url: url,
                statusCode: 304,
                httpVersion: "HTTP/1.1",
                headerFields: headers
            ))
            XCTAssertEqual(
                try URLSessionUIBundleFetcher.interpretManifestResponse(
                    data: Data(),
                    response: resp304,
                    requestURL: url,
                    sentETag: "W/\"6771-1\""
                ),
                .notModified
            )
        }

        // Unsolicited 304, mismatched 304 ETag, cross-origin 304, and 301/302 redirects all fail closed.
        let bare304 = try XCTUnwrap(HTTPURLResponse(url: url, statusCode: 304, httpVersion: "HTTP/1.1", headerFields: nil))
        XCTAssertThrowsError(try URLSessionUIBundleFetcher.interpretManifestResponse(
            data: Data(),
            response: bare304,
            requestURL: url,
            sentETag: nil
        )) { err in
            guard case UIBundleError.fetchFailed = err else {
                return XCTFail("Expected fetchFailed for unsolicited 304, got \(err)")
            }
        }

        let mismatch304 = try XCTUnwrap(HTTPURLResponse(
            url: url,
            statusCode: 304,
            httpVersion: "HTTP/1.1",
            headerFields: ["ETag": "\"different\""]
        ))
        XCTAssertThrowsError(try URLSessionUIBundleFetcher.interpretManifestResponse(
            data: Data(),
            response: mismatch304,
            requestURL: url,
            sentETag: "\"6771-1\""
        )) { err in
            guard case UIBundleError.fetchFailed = err else {
                return XCTFail("Expected fetchFailed for mismatched 304 ETag, got \(err)")
            }
        }

        let evilURL = try XCTUnwrap(URL(string: "https://evil.example.com/ui-bundle/ui-bundle-manifest.json"))
        let crossOrigin304 = try XCTUnwrap(HTTPURLResponse(
            url: evilURL,
            statusCode: 304,
            httpVersion: "HTTP/1.1",
            headerFields: ["ETag": "\"6771-1\""]
        ))
        XCTAssertThrowsError(try URLSessionUIBundleFetcher.interpretManifestResponse(
            data: Data(),
            response: crossOrigin304,
            requestURL: url,
            sentETag: "\"6771-1\""
        )) { err in
            guard case UIBundleError.insecureManifestURL = err else {
                return XCTFail("Expected insecureManifestURL for cross-origin 304, got \(err)")
            }
        }

        for code in [301, 302, 307] {
            let redirect = try XCTUnwrap(HTTPURLResponse(url: url, statusCode: code, httpVersion: "HTTP/1.1", headerFields: nil))
            XCTAssertThrowsError(try URLSessionUIBundleFetcher.interpretManifestResponse(
                data: Data(),
                response: redirect,
                requestURL: url,
                sentETag: "\"6771-1\""
            )) { err in
                guard case UIBundleError.insecureManifestURL = err else {
                    return XCTFail("Expected insecureManifestURL for HTTP \(code), got \(err)")
                }
            }
        }
    }

    func testUIBundleConditionalETagPersistence304AndFailClosedPreservation() async throws {
        let signingKey = Curve25519.Signing.PrivateKey()
        let wrongKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()

        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-ios-etag-\(UUID().uuidString)")
        let bundled = tmp.appendingPathComponent("bundled", isDirectory: true)
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        try FileManager.default.createDirectory(at: bundled.appendingPathComponent("ui/dist"), withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let (bMan, bFiles) = try Self.makeTestUIBundlePack(version: "v1-bundled", css: ":root{--v:1;}", signingKey: nil)
        try bMan.write(to: bundled.appendingPathComponent("ui-bundle-manifest.json"))
        for (rel, data) in bFiles { try data.write(to: bundled.appendingPathComponent(rel)) }

        let baseURL = "https://imp.example.com/ui-bundle"
        let feedURL = "\(baseURL)/ui-bundle-manifest.json"
        let otherBaseURL = "https://imp.example.com/ui-bundle-alt"
        let otherFeedURL = "\(otherBaseURL)/ui-bundle-manifest.json"
        let fetcher = ConditionalMockUIBundleFetcher()

        // Unsolicited 304 without a saved ETag fails closed.
        await fetcher.setManifest(url: feedURL, stub: .notModified)
        let mgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.2",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let unsolicited = await mgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(unsolicited.outcome, .rejected)
        let etagAfterUnsolicited = await mgr.cachedManifestETag(for: feedURL)
        XCTAssertNil(etagAfterUnsolicited)

        // Initial HTTP 200 downloads & stages v2 and persists its ETag across restart.
        let (v2Man, v2Files) = try Self.makeTestUIBundlePack(version: "v2-live", css: ":root{--v:2;}", signingKey: signingKey)
        await fetcher.setManifest(url: feedURL, stub: .response(data: v2Man, etag: "\"etag-v2\""))
        await fetcher.setAssets(baseURL: baseURL, files: v2Files)
        let rV2 = await mgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(rV2.outcome, .updated)
        XCTAssertEqual(rV2.status.activeVersion, "v2-live")
        XCTAssertNil(rV2.status.pendingUpdateVersion)
        XCTAssertNil(rV2.status.toJSONValue().objectValue?["pendingUpdateVersion"])
        let savedV2ETag = await mgr.cachedManifestETag(for: feedURL)
        XCTAssertEqual(savedV2ETag, "\"etag-v2\"")
        let assetsAfterV2 = await fetcher.assetRequests()
        XCTAssertEqual(assetsAfterV2.count, 2)
        let linkTargetBefore = try FileManager.default.destinationOfSymbolicLink(atPath: mgr.currentLinkURL.path)
        let cssBefore = try Data(contentsOf: mgr.currentLinkURL.appendingPathComponent("ui/dist/theme.css"))

        // Fresh UIBundleManager reloads persisted ETag, sends If-None-Match, and takes 304 fast path
        // with zero asset redownloads and an untouched active bundle.
        let reloadedMgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.2",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let r304 = await reloadedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(r304.outcome, .upToDate)
        XCTAssertEqual(r304.status.activeVersion, "v2-live")
        let reqsAfter304 = await fetcher.manifestRequests()
        XCTAssertEqual(
            reqsAfter304.last,
            ConditionalMockUIBundleFetcher.ManifestRequest(url: feedURL, ifNoneMatch: "\"etag-v2\"")
        )
        let assetsAfter304 = await fetcher.assetRequests()
        XCTAssertEqual(assetsAfter304.count, assetsAfterV2.count)
        let linkTargetAfter = try FileManager.default.destinationOfSymbolicLink(atPath: reloadedMgr.currentLinkURL.path)
        let cssAfter = try Data(contentsOf: reloadedMgr.currentLinkURL.appendingPathComponent("ui/dist/theme.css"))
        XCTAssertEqual(linkTargetAfter, linkTargetBefore)
        XCTAssertEqual(cssAfter, cssBefore)

        // Corrupt JSON, wrong Ed25519 signature, incompatible min_app_version, network error,
        // and SHA-256-tampered asset must ALL fail closed without overwriting ETag or active bundle.
        let (badSigMan, _) = try Self.makeTestUIBundlePack(version: "v3-badsig", css: ":root{--v:3;}", signingKey: wrongKey)
        let (futureMan, _) = try Self.makeTestUIBundlePack(version: "v4-future", css: ":root{--v:4;}", minApp: "9.9.9", signingKey: signingKey)
        let (tamperedMan, tamperedFiles) = try Self.makeTestUIBundlePack(version: "v5-tampered", css: ":root{--v:5;}", signingKey: signingKey)
        var brokenFiles = tamperedFiles
        brokenFiles["ui/dist/theme.css"] = Data(":root{--v:evil;}".utf8)
        await fetcher.setAssets(baseURL: baseURL, files: brokenFiles)

        let badStubs: [ConditionalMockUIBundleFetcher.ManifestStub] = [
            .response(data: Data("{not-json".utf8), etag: "\"etag-corrupt\""),
            .response(data: badSigMan, etag: "\"etag-badsig\""),
            .response(data: futureMan, etag: "\"etag-future\""),
            .failure("simulated timeout"),
            .response(data: tamperedMan, etag: "\"etag-tampered\""),
        ]
        for stub in badStubs {
            await fetcher.setManifest(url: feedURL, stub: stub)
            let rejected = await reloadedMgr.checkAndApply(armBootWatchdog: false)
            XCTAssertEqual(rejected.outcome, .rejected)
            XCTAssertEqual(rejected.status.activeVersion, "v2-live")
            let preservedETag = await reloadedMgr.cachedManifestETag(for: feedURL)
            XCTAssertEqual(preservedETag, "\"etag-v2\"")
            let currentCSS = try Data(contentsOf: reloadedMgr.currentLinkURL.appendingPathComponent("ui/dist/theme.css"))
            XCTAssertEqual(currentCSS, cssBefore)
        }

        // Subsequent 304 for the still-valid v2 sends the preserved ETag and clears lastError.
        await fetcher.setManifest(url: feedURL, stub: .response(data: v2Man, etag: "\"etag-v2\""))
        let recovered304 = await reloadedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(recovered304.outcome, .upToDate)
        XCTAssertNil(recovered304.status.lastError)
        let reqsAfterRecovery = await fetcher.manifestRequests()
        XCTAssertEqual(reqsAfterRecovery.last?.ifNoneMatch, "\"etag-v2\"")

        // A different manifest URL must NOT receive feedURL's saved ETag.
        await fetcher.setManifest(url: otherFeedURL, stub: .failure("unreachable"))
        let otherRes = await reloadedMgr.checkAndApply(manifestURL: otherFeedURL, armBootWatchdog: false)
        XCTAssertEqual(otherRes.outcome, .rejected)
        let reqsAfterOther = await fetcher.manifestRequests()
        XCTAssertEqual(
            reqsAfterOther.last,
            ConditionalMockUIBundleFetcher.ManifestRequest(url: otherFeedURL, ifNoneMatch: nil)
        )
        let stillFeedETag = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertEqual(stillFeedETag, "\"etag-v2\"")

        // Concurrent checkAndApply calls for the same URL coalesce into a single manifest fetch.
        let countBeforeDedupe = reqsAfterOther.count
        await fetcher.armManifestGate()
        let m1 = Task { await reloadedMgr.checkAndApply(manifestURL: feedURL, armBootWatchdog: false) }
        await fetcher.waitUntilManifestHeld()
        let m2Started = UIBundleTestClock(0)
        let m2 = Task {
            m2Started.set(1)
            return await reloadedMgr.checkAndApply(manifestURL: feedURL, armBootWatchdog: false)
        }
        while m2Started.now() == 0 {
            await Task.yield()
        }
        try await Task.sleep(nanoseconds: 25_000_000)
        _ = await reloadedMgr.status()
        await fetcher.releaseHeldManifests()
        let m1Res = await m1.value
        let m2Res = await m2.value
        XCTAssertEqual(m1Res.outcome, .upToDate)
        XCTAssertEqual(m2Res.outcome, .upToDate)
        let reqsAfterDedupe = await fetcher.manifestRequests()
        XCTAssertEqual(reqsAfterDedupe.count, countBeforeDedupe + 1)

        // Pinning, resetting, and rolling back each clear the saved ETag so unpin/retry re-fetches.
        await fetcher.setAssets(baseURL: baseURL, files: v2Files)
        _ = try await reloadedMgr.setPinnedToBundled(true)
        let etagAfterPin = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertNil(etagAfterPin)
        _ = try await reloadedMgr.setPinnedToBundled(false)
        let refetchedAfterUnpin = await reloadedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(refetchedAfterUnpin.outcome, .updated)
        XCTAssertEqual(refetchedAfterUnpin.status.activeVersion, "v2-live")

        _ = try await reloadedMgr.resetToBundled()
        let etagAfterReset = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertNil(etagAfterReset)
        let refetchedAfterReset = await reloadedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(refetchedAfterReset.outcome, .updated)

        _ = try await reloadedMgr.rollback(reason: "test rollback")
        let etagAfterRollback = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertNil(etagAfterRollback)
        let quarantinedRetry = await reloadedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(quarantinedRetry.outcome, .rejected)

        // A valid HTTP 200 without an ETag clears any prior saved ETag.
        let (v6Man, v6Files) = try Self.makeTestUIBundlePack(version: "v6-live", css: ":root{--v:6;}", signingKey: signingKey)
        await fetcher.setManifest(url: feedURL, stub: .response(data: v6Man, etag: "\"etag-v6\""))
        await fetcher.setAssets(baseURL: baseURL, files: v6Files)
        let rV6 = await reloadedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(rV6.outcome, .updated)
        let etagV6 = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertEqual(etagV6, "\"etag-v6\"")
        let (v7Man, v7Files) = try Self.makeTestUIBundlePack(version: "v7-live", css: ":root{--v:7;}", signingKey: signingKey)
        await fetcher.setManifest(url: feedURL, stub: .response(data: v7Man, etag: nil))
        await fetcher.setAssets(baseURL: baseURL, files: v7Files)
        let rV7 = await reloadedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(rV7.outcome, .updated)
        let etagV7 = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertNil(etagV7)

        // Stage-only (activateImmediately: false) leaves active bundle untouched and re-verifies
        // fail-closed on activateStagedUpdate (clearing stagedVersion + ETag if tampered on disk).
        let (v8Man, v8Files) = try Self.makeTestUIBundlePack(version: "v8-staged", css: ":root{--v:8;}", signingKey: signingKey)
        await fetcher.setManifest(url: feedURL, stub: .response(data: v8Man, etag: "\"etag-v8\""))
        await fetcher.setAssets(baseURL: baseURL, files: v8Files)
        let rV8 = await reloadedMgr.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(rV8.outcome, .updated)
        XCTAssertEqual(rV8.status.activeVersion, "v7-live")
        XCTAssertEqual(rV8.status.pendingUpdateVersion, "v8-staged")
        XCTAssertEqual(rV8.status.toJSONValue().objectValue?["pendingUpdateVersion"], .string("v8-staged"))
        let stagedCSS = reloadedMgr.bundlesRootURL.appendingPathComponent("releases/v8-staged/ui/dist/theme.css")
        try Data(":root{--v:corrupt;}".utf8).write(to: stagedCSS)
        do {
            _ = try await reloadedMgr.activateStagedUpdate(armBootWatchdog: false)
            XCTFail("Expected tampered staged bundle activation to throw")
        } catch {
            guard case UIBundleError.integrityFailure = error else {
                return XCTFail("Expected integrityFailure, got \(error)")
            }
        }
        let statusAfterTamper = await reloadedMgr.status()
        XCTAssertEqual(statusAfterTamper.activeVersion, "v7-live")
        XCTAssertNil(statusAfterTamper.pendingUpdateVersion)
        let etagAfterTamper = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertNil(etagAfterTamper)

        // Bumping appVersion invalidates the persisted ETag even when bundledVersion is unchanged.
        let rV8Restaged = await reloadedMgr.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(rV8Restaged.outcome, .updated)
        let etagBeforeBump = await reloadedMgr.cachedManifestETag(for: feedURL)
        XCTAssertEqual(etagBeforeBump, "\"etag-v8\"")
        let bumpedAppMgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.3",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let etagAfterBump = await bumpedAppMgr.cachedManifestETag(for: feedURL)
        XCTAssertNil(etagAfterBump)
    }

    @MainActor
    func testUIBundleUpdateCoordinatorTriggersCooldownDedupeAndDeferredReload() async throws {
        XCTAssertEqual(ImpromptuConstants.uiBundleAutoCheckMinIntervalSeconds, 30.0)

        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-ios-coord-\(UUID().uuidString)")
        let bundled = tmp.appendingPathComponent("bundled", isDirectory: true)
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        try FileManager.default.createDirectory(at: bundled.appendingPathComponent("ui/dist"), withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let (bMan, bFiles) = try Self.makeTestUIBundlePack(version: "v1-bundled", css: ":root{--v:1;}", signingKey: nil)
        try bMan.write(to: bundled.appendingPathComponent("ui-bundle-manifest.json"))
        for (rel, data) in bFiles { try data.write(to: bundled.appendingPathComponent(rel)) }

        let (bSignedMan, _) = try Self.makeTestUIBundlePack(version: "v1-bundled", css: ":root{--v:1;}", signingKey: signingKey)
        let (v2Man, v2Files) = try Self.makeTestUIBundlePack(version: "v2-live", css: ":root{--v:2;}", signingKey: signingKey)
        let (v3Man, v3Files) = try Self.makeTestUIBundlePack(version: "v3-live", css: ":root{--v:3;}", signingKey: signingKey)

        let baseURL = "https://imp.example.com/ui-bundle"
        let feedURL = "\(baseURL)/ui-bundle-manifest.json"
        let fetcher = ConditionalMockUIBundleFetcher()
        await fetcher.setManifest(url: feedURL, stub: .response(data: bSignedMan, etag: "\"etag-v1\""))

        let mgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let clock = UIBundleTestClock(1_000_000)
        let viewState = UIBundleTestWebViewState(isActive: true, loadedVersion: "v1-bundled")
        let coord = UIBundleUpdateCoordinator(
            manager: mgr,
            channelConfig: UIBundleChannelConfig(
                defaultManifestURL: feedURL,
                requiredPublicKeyHex: pubHex,
                autoCheckEnabled: true
            ),
            nowMs: { clock.now() }
        )

        // (a) Offline cold launch does not burn the one-shot trigger; once online, cold launch fires.
        let offlineLaunch = await coord.triggerCheck(
            .coldLaunch,
            isOnline: false,
            isWebViewActive: { viewState.isActive },
            loadedVersion: { viewState.loadedVersion }
        )
        XCTAssertEqual(offlineLaunch, .skipped(.offline))
        XCTAssertFalse(coord.didTriggerColdLaunch)
        XCTAssertNil(coord.lastCheckedAtMs)

        let coldLaunch = await coord.triggerCheck(
            .coldLaunch,
            isOnline: true,
            isWebViewActive: { viewState.isActive },
            loadedVersion: { viewState.loadedVersion }
        )
        guard case let .completed(coldRes, coldDedup, coldPending) = coldLaunch else {
            return XCTFail("Expected cold launch to complete, got \(coldLaunch)")
        }
        XCTAssertEqual(coldRes.outcome, .upToDate)
        XCTAssertFalse(coldDedup)
        XCTAssertNil(coldPending)
        XCTAssertTrue(coord.didTriggerColdLaunch)
        XCTAssertEqual(coord.lastCheckedAtMs, 1_000_000)
        let reqsAfterCold = await fetcher.manifestRequests()
        XCTAssertEqual(reqsAfterCold.count, 1)

        let repeatCold = await coord.triggerCheck(
            .coldLaunch,
            isOnline: true,
            isWebViewActive: { viewState.isActive },
            loadedVersion: { viewState.loadedVersion }
        )
        XCTAssertEqual(repeatCold, .skipped(.coldLaunchAlreadyTriggered))

        // (b) Foreground toggles strictly under 30s are skipped; >= 30s triggers a check.
        for offset: Int64 in [1_000, 15_000, 29_999] {
            clock.set(1_000_000 + offset)
            let skipped = await coord.triggerCheck(
                .foreground,
                isOnline: true,
                isWebViewActive: { viewState.isActive },
                loadedVersion: { viewState.loadedVersion }
            )
            XCTAssertEqual(skipped, .skipped(.cooldownActive), "Expected cooldown skip at +\(offset)ms")
        }
        let reqsDuringCooldown = await fetcher.manifestRequests()
        XCTAssertEqual(reqsDuringCooldown.count, 1)

        // (e) At exactly +30s, foreground downloads & stages signed v2 for explicit user opt-in
        // WITHOUT silently activating it or auto-reloading the active WebView.
        await fetcher.setManifest(url: feedURL, stub: .response(data: v2Man, etag: "\"etag-v2\""))
        await fetcher.setAssets(baseURL: baseURL, files: v2Files)
        clock.set(1_030_000)
        let fgUpdate = await coord.triggerCheck(
            .foreground,
            isOnline: true,
            isWebViewActive: { viewState.isActive },
            loadedVersion: { viewState.loadedVersion }
        )
        guard case let .completed(fgRes, fgDedup, fgPending) = fgUpdate else {
            return XCTFail("Expected foreground check at +30s to complete, got \(fgUpdate)")
        }
        XCTAssertEqual(fgRes.outcome, .updated)
        XCTAssertEqual(fgRes.status.activeSource, .bundled)
        XCTAssertEqual(fgRes.status.activeVersion, "v1-bundled")
        XCTAssertEqual(fgRes.status.pendingUpdateVersion, "v2-live")
        XCTAssertEqual(
            try Data(contentsOf: mgr.currentLinkURL.appendingPathComponent("ui/dist/theme.css")),
            Data(":root{--v:1;}".utf8)
        )
        XCTAssertFalse(fgDedup)
        XCTAssertEqual(fgPending, "v2-live")
        XCTAssertEqual(coord.pendingReloadVersion, "v2-live")
        XCTAssertEqual(coord.visibleReloadBannerVersion, "v2-live")
        XCTAssertEqual(coord.inlineStatus, .updateReady(version: "v2-live"))
        XCTAssertEqual(coord.inlineStatus.displayText, "UI update ready — Reload")
        XCTAssertEqual(coord.lastCheckedAtMs, 1_030_000)
        XCTAssertEqual(viewState.reloads, [])
        let assetsAfterV2 = await fetcher.assetRequests()
        XCTAssertEqual(assetsAfterV2.count, 2)

        // Dismissing hides the pill; a cold launch BEFORE user opt-in keeps v1-bundled active and
        // preserves v2-live staged on disk (never silently activated, never quarantined).
        coord.dismissReloadBanner()
        XCTAssertNil(coord.visibleReloadBannerVersion)
        XCTAssertEqual(coord.pendingReloadVersion, "v2-live")
        let nextLaunchMgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let nextLaunchStatus = try await nextLaunchMgr.prepare()
        XCTAssertEqual(nextLaunchStatus.activeSource, .bundled)
        XCTAssertEqual(nextLaunchStatus.activeVersion, "v1-bundled")
        XCTAssertEqual(nextLaunchStatus.pendingUpdateVersion, "v2-live")

        // (c) & (d) Manual check at +5s bypasses the 30s cooldown, hits HTTP 304 with zero asset
        // redownload, deduplicates concurrent manual/foreground checks, and re-surfaces the pill.
        clock.set(1_035_000)
        let reqsBeforeManual = await fetcher.manifestRequests()
        await fetcher.armManifestGate()
        let t1 = Task { @MainActor in
            await coord.triggerCheck(
                .manual,
                isWebViewActive: { viewState.isActive },
                loadedVersion: { viewState.loadedVersion }
            )
        }
        await fetcher.waitUntilManifestHeld()
        XCTAssertTrue(coord.isCheckInFlight)
        XCTAssertEqual(coord.inlineStatus, .checking)
        XCTAssertEqual(coord.inlineStatus.displayText, "Checking…")

        let t2 = Task { @MainActor in
            viewState.secondStarted = true
            return await coord.triggerCheck(
                .manual,
                isWebViewActive: { viewState.isActive },
                loadedVersion: { viewState.loadedVersion }
            )
        }
        let t3 = Task { @MainActor in
            viewState.thirdStarted = true
            return await coord.triggerCheck(
                .foreground,
                isWebViewActive: { viewState.isActive },
                loadedVersion: { viewState.loadedVersion }
            )
        }
        while !viewState.secondStarted || !viewState.thirdStarted {
            await Task.yield()
        }
        await fetcher.releaseHeldManifests()
        let d1 = await t1.value
        let d2 = await t2.value
        let d3 = await t3.value

        guard case let .completed(r1, dedup1, pend1) = d1,
              case let .completed(r2, dedup2, pend2) = d2,
              case let .completed(r3, dedup3, pend3) = d3 else {
            return XCTFail("Expected all concurrent checks to complete: \(d1), \(d2), \(d3)")
        }
        XCTAssertEqual(r1.outcome, .upToDate)
        XCTAssertEqual(r2.outcome, .upToDate)
        XCTAssertEqual(r3.outcome, .upToDate)
        XCTAssertFalse(dedup1)
        XCTAssertTrue(dedup2)
        XCTAssertTrue(dedup3)
        XCTAssertEqual(pend1, "v2-live")
        XCTAssertEqual(pend2, "v2-live")
        XCTAssertEqual(pend3, "v2-live")
        XCTAssertEqual(coord.visibleReloadBannerVersion, "v2-live")
        XCTAssertEqual(coord.lastCheckedAtMs, 1_035_000)
        let reqsAfterManual = await fetcher.manifestRequests()
        XCTAssertEqual(reqsAfterManual.count, reqsBeforeManual.count + 1)
        XCTAssertEqual(reqsAfterManual.last?.ifNoneMatch, "\"etag-v2\"")
        let assetsAfterManual = await fetcher.assetRequests()
        XCTAssertEqual(assetsAfterManual.count, assetsAfterV2.count)
        XCTAssertEqual(viewState.reloads, [])

        // A newer v3 re-shows a previously dismissed pill; backward clock skew does not wedge cooldown.
        coord.dismissReloadBanner()
        XCTAssertNil(coord.visibleReloadBannerVersion)
        await fetcher.setManifest(url: feedURL, stub: .response(data: v3Man, etag: "\"etag-v3\""))
        await fetcher.setAssets(baseURL: baseURL, files: v3Files)
        clock.set(900_000)
        let fgV3 = await coord.triggerCheck(
            .foreground,
            isOnline: true,
            isWebViewActive: { viewState.isActive },
            loadedVersion: { viewState.loadedVersion }
        )
        guard case let .completed(v3Res, _, v3Pending) = fgV3 else {
            return XCTFail("Expected foreground check after backward clock skew, got \(fgV3)")
        }
        XCTAssertEqual(v3Res.outcome, .updated)
        XCTAssertEqual(v3Res.status.activeVersion, "v1-bundled")
        XCTAssertEqual(v3Pending, "v3-live")
        XCTAssertEqual(coord.visibleReloadBannerVersion, "v3-live")
        XCTAssertFalse(FileManager.default.fileExists(
            atPath: mgr.bundlesRootURL.appendingPathComponent("releases/v2-live").path
        ))
        XCTAssertEqual(viewState.reloads, [])

        // Explicit user opt-in activates & persists v3-live once, clears pending state, and every
        // subsequent cold launch boots the stored v3-live automatically.
        let applied = await coord.applyPendingUpdate { activated in
            viewState.reloads.append(activated.activeVersion)
            viewState.loadedVersion = activated.activeVersion
            try? await mgr.beginBootAttempt(uiVersion: activated.activeVersion)
            _ = try? await mgr.confirmBootReady(uiVersion: activated.activeVersion)
        }
        XCTAssertEqual(applied?.activeSource, .hotReload)
        XCTAssertEqual(applied?.activeVersion, "v3-live")
        XCTAssertNil(applied?.pendingUpdateVersion)
        XCTAssertEqual(
            try Data(contentsOf: mgr.currentLinkURL.appendingPathComponent("ui/dist/theme.css")),
            Data(":root{--v:3;}".utf8)
        )
        XCTAssertEqual(viewState.reloads, ["v3-live"])
        XCTAssertNil(coord.pendingReloadVersion)
        XCTAssertNil(coord.visibleReloadBannerVersion)
        XCTAssertEqual(coord.inlineStatus, .upToDate(version: "v3-live"))
        let secondApply = await coord.applyPendingUpdate { activated in
            viewState.reloads.append(activated.activeVersion)
        }
        XCTAssertNil(secondApply)
        XCTAssertEqual(viewState.reloads, ["v3-live"])

        let persistedLaunchMgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let persistedStatus = try await persistedLaunchMgr.prepare()
        XCTAssertEqual(persistedStatus.activeSource, .hotReload)
        XCTAssertEqual(persistedStatus.activeVersion, "v3-live")
        XCTAssertNil(persistedStatus.pendingUpdateVersion)
        let persistedETag = await persistedLaunchMgr.cachedManifestETag(for: feedURL)
        XCTAssertEqual(persistedETag, "\"etag-v3\"")

        // Out-of-band staged status (e.g. launch hydration or BGProcessingTask) surfaces pending
        // opt-in even while the Demo WebView is closed (Zone A), and clears once applied/loaded.
        coord.recordExternalStatus(
            UIBundleStatus(
                activeSource: .hotReload,
                activeVersion: "v3-live",
                bundledVersion: "v1-bundled",
                pinnedToBundled: false,
                pendingUpdateVersion: "v4-bg"
            ),
            isWebViewActive: false,
            loadedVersion: nil
        )
        XCTAssertEqual(coord.visibleReloadBannerVersion, "v4-bg")
        coord.recordExternalStatus(
            UIBundleStatus(
                activeSource: .hotReload,
                activeVersion: "v4-bg",
                bundledVersion: "v1-bundled",
                pinnedToBundled: false
            ),
            isWebViewActive: true,
            loadedVersion: "v4-bg"
        )
        XCTAssertNil(coord.pendingReloadVersion)

        // When autoCheckEnabled is false, unattended triggers skip while manual still runs.
        let disabledCoord = UIBundleUpdateCoordinator(
            manager: mgr,
            channelConfig: UIBundleChannelConfig(
                defaultManifestURL: nil,
                requiredPublicKeyHex: pubHex,
                autoCheckEnabled: false
            ),
            nowMs: { clock.now() }
        )
        let skipCold = await disabledCoord.triggerCheck(.coldLaunch, isWebViewActive: { false })
        let skipFg = await disabledCoord.triggerCheck(.foreground, isWebViewActive: { false })
        XCTAssertEqual(skipCold, .skipped(.autoCheckDisabled))
        XCTAssertEqual(skipFg, .skipped(.autoCheckDisabled))
        let manualDisabled = await disabledCoord.triggerCheck(.manual, isWebViewActive: { false })
        guard case let .completed(manualRes, _, manualPending) = manualDisabled else {
            return XCTFail("Expected manual check to bypass autoCheckDisabled, got \(manualDisabled)")
        }
        XCTAssertEqual(manualRes.outcome, .upToDate)
        XCTAssertNil(manualPending)
        XCTAssertEqual(disabledCoord.inlineStatus, .upToDate(version: "v3-live"))
        XCTAssertEqual(disabledCoord.inlineStatus.displayText, "Up to date (v3-live)")

        // Opting in from Zone A (WebView closed) persists v4 across restart without quarantine,
        // and falls back to boot-confirmed v3 only if the boot watchdog fails after loading.
        let (v4Man, v4Files) = try Self.makeTestUIBundlePack(version: "v4-zonea", css: ":root{--v:4;}", signingKey: signingKey)
        await fetcher.setManifest(url: feedURL, stub: .response(data: v4Man, etag: "\"etag-v4\""))
        await fetcher.setAssets(baseURL: baseURL, files: v4Files)
        let stagedV4 = await disabledCoord.triggerCheck(.manual, isWebViewActive: { false })
        guard case let .completed(v4Res, _, v4Pending) = stagedV4 else {
            return XCTFail("Expected v4 manual stage to complete, got \(stagedV4)")
        }
        XCTAssertEqual(v4Res.status.activeVersion, "v3-live")
        XCTAssertEqual(v4Pending, "v4-zonea")
        let appliedV4 = await disabledCoord.applyPendingUpdate { _ in }
        XCTAssertEqual(appliedV4?.activeVersion, "v4-zonea")
        XCTAssertNil(appliedV4?.pendingUpdateVersion)

        let afterZoneAOptIn = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let v4BootStatus = try await afterZoneAOptIn.prepare()
        XCTAssertEqual(v4BootStatus.activeVersion, "v4-zonea")
        try await afterZoneAOptIn.beginBootAttempt(uiVersion: "v4-zonea")
        let afterCrash = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let rolledBackStatus = try await afterCrash.prepare()
        XCTAssertEqual(rolledBackStatus.activeVersion, "v3-live")
    }

    func testCrossLanguageRustSignedEd25519ManifestVector() throws {
        // Fixed RFC 8032 Ed25519 vector shared verbatim with `clients/mobile/rust/tests/mobile_demo_test.rs`
        // and `clients/mobile/tests/zone_a.test.ts` (guards unescaped `/` in canonicalSigningPayload()).
        let pubHex = "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12"
        let expectedPayload = "{\"asset_manifest_hash\":\"68583ca3ff839fd3\",\"files\":{\"plugins/chat/ui/dist/index.js\":{\"bytes\":23,\"sha256\":\"9b3573034490015288e2eb0111e7e3ff390264bf8896725c55d26c8aef6b5c3a\"},\"ui/dist/asset_manifest.json\":{\"bytes\":154,\"sha256\":\"6c6c916eaf8f2ce5db155f1c2da54aeb593e2bc285572948dac1e32038b56cca\"},\"ui/dist/theme.css\":{\"bytes\":21,\"sha256\":\"1db69af2c3c79529d40ae2d700a0fccda6e99b3900d05ed4b9c2ec902cc214e3\"}},\"key_id\":\"release-2026\",\"min_app_version\":\"0.0.1\",\"plugins\":{\"chat\":{\"files\":1,\"hash\":\"0079527c632f9dc1\"}},\"schema_version\":1,\"ui_version\":\"crosslang-v1\"}"
        let sigHex = "c07bf7c15becd1e509381999abc0145c1de4d3e4718299cc0e85aa96484291fca83d2b1e1b734f24a7c641bfcf943ef224e95aee00257fca2c6986bd78792608"

        let manifest = UIBundleManifest(
            schemaVersion: 1,
            uiVersion: "crosslang-v1",
            minAppVersion: "0.0.1",
            assetManifestHash: "68583ca3ff839fd3",
            files: [
                "ui/dist/theme.css": UIBundleFileEntry(
                    bytes: 21,
                    sha256: "1db69af2c3c79529d40ae2d700a0fccda6e99b3900d05ed4b9c2ec902cc214e3"
                ),
                "plugins/chat/ui/dist/index.js": UIBundleFileEntry(
                    bytes: 23,
                    sha256: "9b3573034490015288e2eb0111e7e3ff390264bf8896725c55d26c8aef6b5c3a"
                ),
                "ui/dist/asset_manifest.json": UIBundleFileEntry(
                    bytes: 154,
                    sha256: "6c6c916eaf8f2ce5db155f1c2da54aeb593e2bc285572948dac1e32038b56cca"
                ),
            ],
            plugins: ["chat": UIBundlePluginEntry(files: 1, hash: "0079527c632f9dc1")],
            keyId: "release-2026",
            signature: sigHex
        )

        let payload = try XCTUnwrap(String(data: manifest.canonicalSigningPayload(), encoding: .utf8))
        XCTAssertFalse(payload.contains("\\/"), "canonicalSigningPayload must not escape '/' as '\\/'")
        XCTAssertEqual(payload, expectedPayload)
        XCTAssertNoThrow(try manifest.verifySignature(publicKeyHex: pubHex))

        let tampered = UIBundleManifest(
            schemaVersion: manifest.schemaVersion,
            uiVersion: manifest.uiVersion,
            minAppVersion: manifest.minAppVersion,
            assetManifestHash: manifest.assetManifestHash,
            files: manifest.files,
            plugins: manifest.plugins,
            keyId: manifest.keyId,
            signature: "d" + String(sigHex.dropFirst())
        )
        XCTAssertThrowsError(try tampered.verifySignature(publicKeyHex: pubHex))
    }

    func testCrossLanguageAssetManifestHashVectorAndZoneABundleVerification() throws {
        // Shared verbatim with `clients/mobile/rust/tests/mobile_demo_test.rs` and `mobile_release_test.sh`.
        let expectedAMHash = "d611ba00b69c0092"
        let bootCSS = Data("body{margin:0}\n".utf8)
        let themeCSS = Data(":root{--imp-v:1}\n".utf8)
        let bootSHA = UIBundleManifest.sha256Hex(bootCSS)
        let themeSHA = UIBundleManifest.sha256Hex(themeCSS)
        let amJSON = """
        {"schema_version":1,"asset_manifest_hash":"\(expectedAMHash)","ui_version":"\(expectedAMHash)","assets":{"ui/boot.css":{"bytes":\(bootCSS.count),"gzip_bytes":31,"mime":"text/css; charset=utf-8","sha16":"\(bootSHA.prefix(16))","sha256":"\(bootSHA)"},"ui/theme.css":{"bytes":\(themeCSS.count),"gzip_bytes":37,"mime":"text/css; charset=utf-8","sha16":"\(themeSHA.prefix(16))","sha256":"\(themeSHA)"}}}
        """
        let payloads: [String: Data] = [
            "ui/dist/asset_manifest.json": Data(amJSON.utf8),
            "ui/dist/theme.css": themeCSS,
            "www/index.html": Data("<!doctype html><div id=\"imp-root\"></div>\n".utf8),
            "www/zone-a/app.js": Data("export const mountZoneA = () => {};\n".utf8),
            "www/zone-a/zone_a.css": Data(".imp-za { display: block; }\n".utf8),
            "www/assets/\(expectedAMHash)/ui/theme.css": themeCSS,
        ]
        var entries: [String: UIBundleFileEntry] = [:]
        for (rel, data) in payloads {
            entries[rel] = UIBundleFileEntry(bytes: UInt64(data.count), sha256: UIBundleManifest.sha256Hex(data))
        }
        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let unsigned = UIBundleManifest(
            schemaVersion: 1,
            uiVersion: "ota-zone-a-v1",
            minAppVersion: "0.2.0",
            assetManifestHash: expectedAMHash,
            files: entries,
            plugins: [:],
            keyId: "pages-ota-v1",
            signature: nil
        )
        let sigHex = try signingKey.signature(for: unsigned.canonicalSigningPayload())
            .map { String(format: "%02x", $0) }.joined()
        let signed = UIBundleManifest(
            schemaVersion: 1,
            uiVersion: "ota-zone-a-v1",
            minAppVersion: "0.2.0",
            assetManifestHash: expectedAMHash,
            files: entries,
            plugins: [:],
            keyId: "pages-ota-v1",
            signature: sigHex
        )

        let fm = FileManager.default
        let dir = fm.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("imp-ios-amvec-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: dir) }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        try JSONEncoder().encode(signed).write(to: dir.appendingPathComponent("ui-bundle-manifest.json"))
        for (rel, data) in payloads {
            let dst = dir.appendingPathComponent(rel)
            try fm.createDirectory(at: dst.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: dst)
        }

        let verified = try UIBundleManager.verifyBundleDirectory(
            dir,
            currentAppVersion: "0.2.0",
            requiredPublicKeyHex: pubHex
        )
        XCTAssertTrue(verified.hasZoneAEntryPoint)
        XCTAssertEqual(verified.assetManifestHash, expectedAMHash)

        // Legacy `key\0sha\0`-only asset_manifest.json without sha16/gzip_bytes/mime fails closed.
        var legacyHasher = SHA256()
        legacyHasher.update(data: Data("ui/theme.css\0\(themeSHA)\0".utf8))
        let legacyHash = legacyHasher.finalize().prefix(8).map { String(format: "%02x", $0) }.joined()
        let legacyAM = Data("""
        {"schema_version":1,"asset_manifest_hash":"\(legacyHash)","ui_version":"\(legacyHash)","assets":{"ui/theme.css":{"bytes":\(themeCSS.count),"sha256":"\(themeSHA)"}}}
        """.utf8)
        let legacyDir = fm.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("imp-ios-amlegacy-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: legacyDir) }
        try fm.createDirectory(at: legacyDir.appendingPathComponent("ui/dist"), withIntermediateDirectories: true)
        try legacyAM.write(to: legacyDir.appendingPathComponent("ui/dist/asset_manifest.json"))
        try themeCSS.write(to: legacyDir.appendingPathComponent("ui/dist/theme.css"))
        let legacyManifest = UIBundleManifest(
            schemaVersion: 1,
            uiVersion: "legacy-hash",
            minAppVersion: "0.2.0",
            assetManifestHash: legacyHash,
            files: [
                "ui/dist/asset_manifest.json": UIBundleFileEntry(
                    bytes: UInt64(legacyAM.count),
                    sha256: UIBundleManifest.sha256Hex(legacyAM)
                ),
                "ui/dist/theme.css": UIBundleFileEntry(bytes: UInt64(themeCSS.count), sha256: themeSHA),
            ],
            plugins: [:],
            keyId: nil,
            signature: nil
        )
        try JSONEncoder().encode(legacyManifest).write(to: legacyDir.appendingPathComponent("ui-bundle-manifest.json"))
        XCTAssertThrowsError(
            try UIBundleManager.verifyBundleDirectory(legacyDir, currentAppVersion: "0.2.0")
        )
    }

    @MainActor
    func testZoneAOTAResolutionOptInPersistenceTamperConfinementAndWatchdogRollback() async throws {
        let fm = FileManager.default
        let tmp = fm.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("imp-ios-zonea-ota-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: tmp) }
        let bundled = tmp.appendingPathComponent("bundled-ui", isDirectory: true)
        let bundledWWW = tmp.appendingPathComponent("bundled-www", isDirectory: true).standardizedFileURL
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        try fm.createDirectory(at: bundled.appendingPathComponent("ui/dist"), withIntermediateDirectories: true)
        try fm.createDirectory(at: bundledWWW, withIntermediateDirectories: true)
        try Data("<!doctype html>bundled\n".utf8).write(to: bundledWWW.appendingPathComponent("index.html"))

        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let (bMan, bFiles) = try Self.makeTestUIBundlePack(
            version: "v1-bundled",
            css: ":root{--v:1;}",
            signingKey: nil
        )
        try bMan.write(to: bundled.appendingPathComponent("ui-bundle-manifest.json"))
        for (rel, data) in bFiles {
            try data.write(to: bundled.appendingPathComponent(rel))
        }

        func zoneAFiles(tag: String) -> [String: Data] {
            [
                "www/index.html": Data("<!doctype html><div id=\"imp-root\">\(tag)</div>\n".utf8),
                "www/zone-a/app.js": Data("export const tag = '\(tag)';\n".utf8),
                "www/zone-a/zone_a.css": Data(".imp-za { opacity: 1; }\n".utf8),
                "www/assets/0123456789abcdef/ui/theme.css": Data(":root{--za:\(tag);}\n".utf8),
            ]
        }

        let baseURL = "https://imp.example.com/ui-bundle"
        let feedURL = "\(baseURL)/ui-bundle-manifest.json"
        let fetcher = ConditionalMockUIBundleFetcher()
        let channel = UIBundleChannelConfig(
            defaultManifestURL: feedURL,
            requiredPublicKeyHex: pubHex,
            autoCheckEnabled: true
        )
        func makeManager() -> UIBundleManager {
            UIBundleManager(
                appSupportURL: support,
                bundledURL: bundled,
                bundledZoneAURL: bundledWWW,
                appVersion: "0.0.1",
                requiredPublicKeyHex: pubHex,
                defaultManifestURL: feedURL,
                fetcher: fetcher
            )
        }

        let mgr = makeManager()
        let initialRoot = await mgr.resolveZoneARoot()
        XCTAssertEqual(initialRoot, ZoneARootResolution(rootURL: bundledWWW, source: .bundled, version: "v1-bundled"))
        let initialURL = await mgr.resolveZoneARootURL()
        XCTAssertEqual(initialURL, bundledWWW)

        // Stage v2-za: never silently activates, even across a cold launch before user opt-in.
        let (v2Man, v2Files) = try Self.makeTestUIBundlePack(
            version: "v2-za",
            css: ":root{--v:2;}",
            signingKey: signingKey,
            extraFiles: zoneAFiles(tag: "v2")
        )
        await fetcher.setManifest(url: feedURL, stub: .response(data: v2Man, etag: "\"etag-v2\""))
        await fetcher.setAssets(baseURL: baseURL, files: v2Files)
        let coord = UIBundleUpdateCoordinator(manager: mgr, channelConfig: channel)
        let stagedDecision = await coord.triggerCheck(.manual, isWebViewActive: { false })
        guard case let .completed(stagedRes, _, pendingV2) = stagedDecision else {
            return XCTFail("Expected staged v2-za, got \(stagedDecision)")
        }
        XCTAssertEqual(stagedRes.outcome, .updated)
        XCTAssertEqual(stagedRes.status.activeVersion, "v1-bundled")
        XCTAssertEqual(pendingV2, "v2-za")
        let preOptInRoot = await mgr.resolveZoneARootURL()
        XCTAssertEqual(preOptInRoot, bundledWWW)

        let coldBeforeOptIn = makeManager()
        let coldPreStatus = try await coldBeforeOptIn.prepare()
        XCTAssertEqual(coldPreStatus.activeSource, .bundled)
        XCTAssertEqual(coldPreStatus.pendingUpdateVersion, "v2-za")
        let coldPreRoot = await coldBeforeOptIn.resolveZoneARootURL()
        XCTAssertEqual(coldPreRoot, bundledWWW)

        // Explicit user opt-in activates & persists v2-za and resolves canonical releases/v2-za/www.
        let coord2 = UIBundleUpdateCoordinator(manager: coldBeforeOptIn, channelConfig: channel)
        coord2.recordExternalStatus(coldPreStatus, isWebViewActive: false, loadedVersion: nil)
        let appliedV2 = await coord2.applyPendingUpdate { _ in }
        XCTAssertEqual(appliedV2?.activeSource, .hotReload)
        XCTAssertEqual(appliedV2?.activeVersion, "v2-za")
        let expectedV2WWW = support
            .appendingPathComponent("ui-bundles/releases/v2-za/www", isDirectory: true)
            .resolvingSymlinksInPath()
            .standardizedFileURL
        let v2Root = await coldBeforeOptIn.resolveZoneARoot()
        XCTAssertEqual(v2Root, ZoneARootResolution(rootURL: expectedV2WWW, source: .hotReload, version: "v2-za"))

        // ZoneAAssetResolver confines capacitor://localhost strictly inside the active OTA www/ root.
        let secretFile = support.appendingPathComponent("secret.txt")
        try Data("top-secret".utf8).write(to: secretFile)
        let okIndex = ZoneAAssetResolver.resolve(
            requestURL: try XCTUnwrap(URL(string: "capacitor://localhost/index.html")),
            wwwRoot: expectedV2WWW
        )
        if case let .success(asset) = okIndex {
            XCTAssertEqual(asset.fileURL, expectedV2WWW.appendingPathComponent("index.html").standardizedFileURL)
        } else {
            XCTFail("Expected OTA www/index.html to resolve, got \(okIndex)")
        }
        for escape in [
            "capacitor://localhost/../ui-bundle-manifest.json",
            "capacitor://localhost/%2e%2e/ui-bundle-manifest.json",
            "capacitor://localhost/../../../../secret.txt",
        ] {
            let res = ZoneAAssetResolver.resolve(
                requestURL: try XCTUnwrap(URL(string: escape)),
                wwwRoot: expectedV2WWW
            )
            XCTAssertEqual(res, .failure(.forbiddenPath), "Expected forbidden for \(escape)")
        }
        let symlinkWWW = tmp.appendingPathComponent("symlink-www", isDirectory: true)
        try fm.createDirectory(at: symlinkWWW, withIntermediateDirectories: true)
        try fm.createSymbolicLink(
            atPath: symlinkWWW.appendingPathComponent("leak.txt").path,
            withDestinationPath: secretFile.path
        )
        XCTAssertEqual(
            ZoneAAssetResolver.resolve(
                requestURL: try XCTUnwrap(URL(string: "capacitor://localhost/leak.txt")),
                wwwRoot: symlinkWWW
            ),
            .failure(.forbiddenPath)
        )

        // Confirm Zone A boot (Demo still closed): persists across cold launch without quarantine.
        try await coldBeforeOptIn.beginBootAttempt(uiVersion: "v2-za", surface: .zoneA)
        _ = try await coldBeforeOptIn.confirmBootReady(uiVersion: "v2-za", surface: .zoneA)
        let coldAfterOptIn = makeManager()
        let persistedV2Root = await coldAfterOptIn.resolveZoneARoot()
        XCTAssertEqual(persistedV2Root, ZoneARootResolution(rootURL: expectedV2WWW, source: .hotReload, version: "v2-za"))

        // Tampered and missing www/ files fail closed before staging.
        let (badFetchMan, badFetchFiles) = try Self.makeTestUIBundlePack(
            version: "v-bad-fetch",
            css: ":root{--v:21;}",
            signingKey: signingKey,
            extraFiles: zoneAFiles(tag: "bad")
        )
        var tamperedFetchFiles = badFetchFiles
        tamperedFetchFiles["www/zone-a/app.js"] = Data("tampered".utf8)
        let badBase = "https://imp.example.com/bad-fetch"
        await fetcher.setManifest(url: "\(badBase)/ui-bundle-manifest.json", stub: .response(data: badFetchMan, etag: nil))
        await fetcher.setAssets(baseURL: badBase, files: tamperedFetchFiles)
        let badFetchRes = await coldAfterOptIn.checkAndApply(
            manifestURL: "\(badBase)/ui-bundle-manifest.json",
            armBootWatchdog: false,
            activateImmediately: false
        )
        XCTAssertEqual(badFetchRes.outcome, .rejected)
        XCTAssertNil(badFetchRes.status.pendingUpdateVersion)

        var missingFetchFiles = badFetchFiles
        missingFetchFiles.removeValue(forKey: "www/zone-a/app.js")
        let missingBase = "https://imp.example.com/missing-fetch"
        await fetcher.setManifest(url: "\(missingBase)/ui-bundle-manifest.json", stub: .response(data: badFetchMan, etag: nil))
        await fetcher.setAssets(baseURL: missingBase, files: missingFetchFiles)
        let missingFetchRes = await coldAfterOptIn.checkAndApply(
            manifestURL: "\(missingBase)/ui-bundle-manifest.json",
            armBootWatchdog: false,
            activateImmediately: false
        )
        XCTAssertEqual(missingFetchRes.outcome, .rejected)
        XCTAssertNil(missingFetchRes.status.pendingUpdateVersion)

        // Tampered www/ file inside a staged release fails closed on activateStagedUpdate.
        let (diskMan, diskFiles) = try Self.makeTestUIBundlePack(
            version: "v-tamper-disk",
            css: ":root{--v:22;}",
            signingKey: signingKey,
            extraFiles: zoneAFiles(tag: "disk")
        )
        await fetcher.setManifest(url: feedURL, stub: .response(data: diskMan, etag: "\"etag-disk\""))
        await fetcher.setAssets(baseURL: baseURL, files: diskFiles)
        let stagedDisk = await coldAfterOptIn.checkAndApply(
            manifestURL: feedURL,
            armBootWatchdog: false,
            activateImmediately: false
        )
        XCTAssertEqual(stagedDisk.status.pendingUpdateVersion, "v-tamper-disk")
        try Data("corrupted-on-disk".utf8).write(
            to: support.appendingPathComponent("ui-bundles/releases/v-tamper-disk/www/zone-a/app.js")
        )
        do {
            _ = try await coldAfterOptIn.activateStagedUpdate(armBootWatchdog: false)
            XCTFail("Expected activateStagedUpdate to reject tampered staged www/zone-a/app.js")
        } catch {
            // Expected fail-closed rejection.
        }
        let afterDiskRejectStatus = await coldAfterOptIn.status()
        XCTAssertEqual(afterDiskRejectStatus.activeVersion, "v2-za")
        XCTAssertNil(afterDiskRejectStatus.pendingUpdateVersion)
        let afterDiskRejectRoot = await coldAfterOptIn.resolveZoneARootURL()
        XCTAssertEqual(afterDiskRejectRoot, expectedV2WWW)

        // Boot watchdog ignores pre-commit ready DOM, confirms after commit, and times out hung JS.
        let probeState = UIBundleTestWatchdogProbeState()
        let uncommittedOutcome = await UIBundleBootWatchdog.awaitReady(
            timeoutSeconds: 0.05,
            pollIntervalNanoseconds: 10_000_000,
            isCommitted: { false },
            probeReady: {
                probeState.probeCountBeforeCommit += 1
                return true
            }
        )
        XCTAssertEqual(uncommittedOutcome, .timedOut)
        XCTAssertEqual(probeState.probeCountBeforeCommit, 0)

        let readyOutcome = await UIBundleBootWatchdog.awaitReady(
            timeoutSeconds: 0.5,
            pollIntervalNanoseconds: 10_000_000,
            isCommitted: { true },
            probeReady: {
                probeState.readyTicks += 1
                return probeState.readyTicks >= 2
            }
        )
        XCTAssertEqual(readyOutcome, .ready)

        let hungOutcome = await UIBundleBootWatchdog.awaitReady(
            timeoutSeconds: 0.25,
            pollIntervalNanoseconds: 5_000_000,
            isCommitted: { true },
            probeReady: {
                await withCheckedContinuation { continuation in
                    probeState.hungContinuation = continuation
                }
            }
        )
        XCTAssertEqual(hungOutcome, .timedOut)
        XCTAssertNotNil(probeState.hungContinuation)
        probeState.hungContinuation?.resume(returning: false)

        // Broken v3-bad-za times out and rolls back to Zone A-confirmed LKG v2-za.
        let (v3Man, v3Files) = try Self.makeTestUIBundlePack(
            version: "v3-bad-za",
            css: ":root{--v:3;}",
            signingKey: signingKey,
            extraFiles: zoneAFiles(tag: "v3")
        )
        await fetcher.setManifest(url: feedURL, stub: .response(data: v3Man, etag: "\"etag-v3\""))
        await fetcher.setAssets(baseURL: baseURL, files: v3Files)
        _ = await coldAfterOptIn.checkAndApply(manifestURL: feedURL, armBootWatchdog: false, activateImmediately: false)
        _ = try await coldAfterOptIn.activateStagedUpdate(armBootWatchdog: false)
        try await coldAfterOptIn.beginBootAttempt(uiVersion: "v3-bad-za", surface: .zoneA)
        let v3Watchdog = await UIBundleBootWatchdog.awaitReady(
            timeoutSeconds: 0.05,
            pollIntervalNanoseconds: 10_000_000,
            isCommitted: { true },
            probeReady: { false }
        )
        XCTAssertEqual(v3Watchdog, .timedOut)
        let rolledToV2 = try await coldAfterOptIn.rollback(reason: "Zone A v3-bad-za timeout")
        XCTAssertEqual(rolledToV2.activeVersion, "v2-za")
        let rolledV2Root = await coldAfterOptIn.resolveZoneARoot()
        XCTAssertEqual(rolledV2Root, ZoneARootResolution(rootURL: expectedV2WWW, source: .hotReload, version: "v2-za"))

        // Independent surfaces: confirming Demo does not clear a crashing Zone A boot attempt.
        let (v4Man, v4Files) = try Self.makeTestUIBundlePack(
            version: "v4-crash-za",
            css: ":root{--v:4;}",
            signingKey: signingKey,
            extraFiles: zoneAFiles(tag: "v4")
        )
        await fetcher.setManifest(url: feedURL, stub: .response(data: v4Man, etag: "\"etag-v4\""))
        await fetcher.setAssets(baseURL: baseURL, files: v4Files)
        _ = await coldAfterOptIn.checkAndApply(manifestURL: feedURL, armBootWatchdog: false, activateImmediately: false)
        _ = try await coldAfterOptIn.activateStagedUpdate(armBootWatchdog: false)
        try await coldAfterOptIn.beginBootAttempt(uiVersion: "v4-crash-za", surface: .workbench)
        _ = try await coldAfterOptIn.confirmBootReady(uiVersion: "v4-crash-za", surface: .workbench)
        try await coldAfterOptIn.beginBootAttempt(uiVersion: "v4-crash-za", surface: .zoneA)
        let afterV4Crash = makeManager()
        let recoveredV2 = try await afterV4Crash.prepare()
        XCTAssertEqual(recoveredV2.activeVersion, "v2-za")
        let recoveredV2Root = await afterV4Crash.resolveZoneARootURL()
        XCTAssertEqual(recoveredV2Root, expectedV2WWW)

        // Second rollback (if LKG v2-za also fails) reaches immutable bundled www/ (never bricked).
        let rolledToBundled = try await afterV4Crash.rollback(reason: "Zone A v2-za timeout")
        XCTAssertEqual(rolledToBundled.activeSource, .bundled)
        let bundledAfterRollback = await afterV4Crash.resolveZoneARoot()
        XCTAssertEqual(bundledAfterRollback, ZoneARootResolution(rootURL: bundledWWW, source: .bundled, version: "v1-bundled"))

        // Older OTA manifest without www/index.html falls back to bundled www/ while serving OTA Demo UI.
        let (v5Man, v5Files) = try Self.makeTestUIBundlePack(
            version: "v5-legacy",
            css: ":root{--v:5;}",
            signingKey: signingKey
        )
        await fetcher.setManifest(url: feedURL, stub: .response(data: v5Man, etag: "\"etag-v5\""))
        await fetcher.setAssets(baseURL: baseURL, files: v5Files)
        _ = await afterV4Crash.checkAndApply(manifestURL: feedURL, armBootWatchdog: false, activateImmediately: false)
        let v5Status = try await afterV4Crash.activateStagedUpdate(armBootWatchdog: false)
        XCTAssertEqual(v5Status?.activeSource, .hotReload)
        XCTAssertEqual(v5Status?.activeVersion, "v5-legacy")
        let v5ZoneARoot = await afterV4Crash.resolveZoneARoot()
        XCTAssertEqual(v5ZoneARoot, ZoneARootResolution(rootURL: bundledWWW, source: .bundled, version: "v1-bundled"))
        let v5AssetsPath = await afterV4Crash.activeAssetsRootPath()
        let unwrappedV5Path = try XCTUnwrap(v5AssetsPath)
        let v5ResolvedAssets = URL(fileURLWithPath: unwrappedV5Path, isDirectory: true)
            .resolvingSymlinksInPath().standardizedFileURL
        XCTAssertEqual(
            v5ResolvedAssets.path,
            support.appendingPathComponent("ui-bundles/releases/v5-legacy", isDirectory: true)
                .resolvingSymlinksInPath().standardizedFileURL.path
        )

        // Pin, reset, and post-activation www/ tamper all fall back cleanly to bundled www/.
        let (v6Man, v6Files) = try Self.makeTestUIBundlePack(
            version: "v6-za",
            css: ":root{--v:6;}",
            signingKey: signingKey,
            extraFiles: zoneAFiles(tag: "v6")
        )
        await fetcher.setManifest(url: feedURL, stub: .response(data: v6Man, etag: "\"etag-v6\""))
        await fetcher.setAssets(baseURL: baseURL, files: v6Files)
        _ = await afterV4Crash.checkAndApply(manifestURL: feedURL, armBootWatchdog: false, activateImmediately: false)
        _ = try await afterV4Crash.activateStagedUpdate(armBootWatchdog: false)
        let v6BeforePin = await afterV4Crash.resolveZoneARoot()
        XCTAssertEqual(v6BeforePin.source, .hotReload)
        _ = try await afterV4Crash.setPinnedToBundled(true)
        let pinnedRoot = await afterV4Crash.resolveZoneARootURL()
        XCTAssertEqual(pinnedRoot, bundledWWW)

        _ = try await afterV4Crash.setPinnedToBundled(false)
        _ = await afterV4Crash.checkAndApply(manifestURL: feedURL, armBootWatchdog: false, activateImmediately: false)
        _ = try await afterV4Crash.activateStagedUpdate(armBootWatchdog: false)
        _ = try await afterV4Crash.resetToBundled()
        let resetRoot = await afterV4Crash.resolveZoneARootURL()
        XCTAssertEqual(resetRoot, bundledWWW)

        _ = await afterV4Crash.checkAndApply(manifestURL: feedURL, armBootWatchdog: false, activateImmediately: false)
        _ = try await afterV4Crash.activateStagedUpdate(armBootWatchdog: false)
        let v6Index = support.appendingPathComponent("ui-bundles/releases/v6-za/www/index.html")
        try Data("<!doctype html>tampered\n".utf8).write(to: v6Index)
        let tamperedActiveRoot = await afterV4Crash.resolveZoneARoot()
        XCTAssertEqual(tamperedActiveRoot, ZoneARootResolution(rootURL: bundledWWW, source: .bundled, version: "v1-bundled"))
    }
    // MARK: - S8 Optimistic Parallel Warmed Zone B Boot, Identity Isolation & Bridge

    func testPrincipalHashParityAndRegistryRoundTripPreservesNativeBinding() async throws {
        XCTAssertEqual(PrincipalHash.compute("human:owner"), "3e42b57309fcaff36495f8aa68182fc5")
        XCTAssertEqual(PrincipalHash.compute("owner"), "3e42b57309fcaff36495f8aa68182fc5")
        XCTAssertEqual(PrincipalHash.compute("alice"), "eda95b9f20dd32b1a4734df3d71c5e0b")
        XCTAssertEqual(PrincipalHash.compute("human:bob"), "982d33977f5f6cfdccab746598853f11")
        XCTAssertEqual(PrincipalHash.compute("", authRequired: false), "5430eeed859cad61d925097ec4f53246")
        XCTAssertTrue(PrincipalHash.isValid("3e42b57309fcaff36495f8aa68182fc5"))
        XCTAssertFalse(PrincipalHash.isValid("3E42B57309FCAFF36495F8AA68182FC5"))
        XCTAssertFalse(PrincipalHash.isValid("short"))

        let cold = try makeSavedInstance(pairingId: pairingA, warmedVersion: nil)
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA))
        let regStore = try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [cold]))
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: MockHTTPTransport { _ in throw HTTPTransportError.offline("unused") }),
            credentialStore: creds,
            registryStore: regStore,
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        let warmed = try await coord.recordWarm(
            pairingId: pairingA,
            report: WarmReport(uiVersion: "v1_abc", assetManifestHash: "hash_1234", schemaVersion: 2, assetCount: 12, decodedBytes: 4096)
        )
        let shell = try XCTUnwrap(warmed.instance(forPairingId: pairingA)?.offlineShell)
        XCTAssertEqual(shell.instanceId, instanceA)
        XCTAssertEqual(shell.principalHash, PrincipalHash.compute("human:owner"))
        XCTAssertEqual(try InstanceRegistry.decode(data: try warmed.encodeData()), warmed)

        // Zone A v1 round-trip omits optional identity tags; saveRegistry restores them for the same warm.
        var stripped = warmed
        _ = stripped.updateInstance(pairingId: pairingA) {
            $0.offlineShell?.instanceId = nil
            $0.offlineShell?.principalHash = nil
        }
        let saved = try await coord.saveRegistry(stripped)
        XCTAssertEqual(saved.instance(forPairingId: pairingA)?.offlineShell?.instanceId, instanceA)
        XCTAssertEqual(saved.instance(forPairingId: pairingA)?.offlineShell?.principalHash, PrincipalHash.compute("human:owner"))

        // Forged identity tags on a different warm record are stripped so JS cannot mint optimistic trust.
        var forged = warmed
        _ = forged.updateInstance(pairingId: pairingA) {
            $0.offlineShell?.warmedUIVersion = "v9_forged"
            $0.offlineShell?.principalHash = PrincipalHash.compute("human:bob")
        }
        let sanitized = try await coord.saveRegistry(forged)
        XCTAssertNil(sanitized.instance(forPairingId: pairingA)?.offlineShell?.instanceId)
        XCTAssertNil(sanitized.instance(forPairingId: pairingA)?.offlineShell?.principalHash)
    }

    func testOptimisticParallelBootPromotesWithSingleRouteDeliveryAndRewarm() async throws {
        let ownerHash = PrincipalHash.compute("human:owner")
        let inst = try makeSavedInstance(
            pairingId: pairingA,
            warmedVersion: "v1_abc",
            shellInstanceId: instanceA,
            shellPrincipalHash: ownerHash
        )
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA))
        let regStore = try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [inst]))
        let part = MockPartitionManager()
        let helloV2 = makeHelloData(uiVersion: "v2_next")
        let sessionOK = makeSessionResponse(token: "sess_opt_1")
        let transport = MockHTTPTransport { req in
            if req.url.path == "/.well-known/impromptu" {
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloV2)
            }
            if req.url.path == "/api/auth/session" {
                return sessionOK
            }
            return HTTPResponse(statusCode: 404)
        }
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: creds,
            registryStore: regStore,
            partitionManager: part,
            nowMs: { [baseNowMs] in baseNowMs }
        )

        // 1. beginOpen returns immediately with zero network requests and mounts exact cached shell URL.
        let route = try InstanceRoute(view: "chat", channel: "ops", thread: "t-9")
        let initial = try await coord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: route,
            environment: NetworkEnvironment(isSatisfied: true)
        )
        XCTAssertTrue(transport.requests.isEmpty)
        guard case let .openOptimistic(_, _, shellURL, expectedVer, ph, timeout, gen1, _) = initial else {
            return XCTFail("Expected openOptimistic, got \(initial)")
        }
        XCTAssertEqual(shellURL.absoluteString, "https://lab.example.com/shell.html?v=v1_abc")
        XCTAssertEqual(expectedVer, "v1_abc")
        XCTAssertEqual(ph, ownerHash)
        XCTAssertEqual(timeout, 5.0)

        // Shell becomes ready before probe completes: deep link is delivered once here.
        let (readyTr, _) = try await coord.applyBootEvent(pairingId: pairingA, generation: gen1) {
            $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: gen1)
        }
        XCTAssertEqual(readyTr, .revealReady(bufferedRoutes: [route]))

        // Parallel probe + session succeeds with newer ui_version -> promoted in-place, no duplicate route, needsRewarm=true.
        let outcome1 = try await coord.completeOptimisticOpen(pairingId: pairingA, generation: gen1, route: route)
        guard case let .promoteOnline(updated, _, _, minted, promotion, needsRewarm, _) = outcome1 else {
            return XCTFail("Expected promoteOnline, got \(outcome1)")
        }
        XCTAssertEqual(minted?.cookie.value, "sess_opt_1")
        XCTAssertEqual(promotion, .promoted(bufferedRoutes: []))
        XCTAssertTrue(needsRewarm)
        XCTAssertEqual(updated.offlineShell?.needsRewarm, true)
        XCTAssertEqual(updated.handshake.uiVersion, "v2_next")
        XCTAssertTrue(part.events.isEmpty)

        // 2. Probe finishes BEFORE shell reports ready -> awaitingShellReady, then ready delivers route once.
        let route2 = try InstanceRoute(view: "tasks")
        guard case let .openOptimistic(_, _, _, _, _, _, gen2, _) = try await coord.beginOpen(
            pairingId: pairingA,
            mode: .online,
            route: route2,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected second openOptimistic")
        }
        let outcome2 = try await coord.completeOptimisticOpen(pairingId: pairingA, generation: gen2, route: route2)
        guard case let .promoteOnline(_, _, _, _, promo2, _, _) = outcome2 else {
            return XCTFail("Expected promoteOnline, got \(outcome2)")
        }
        XCTAssertEqual(promo2, .awaitingShellReady)
        let (staleTr, _) = try await coord.applyBootEvent(pairingId: pairingA, generation: gen1) {
            $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: gen1)
        }
        XCTAssertEqual(staleTr, .none)
        let (ready2, _) = try await coord.applyBootEvent(pairingId: pairingA, generation: gen2) {
            $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: gen2)
        }
        XCTAssertEqual(ready2, .revealReady(bufferedRoutes: [route2]))
        let isLatched = await coord.isOfflineBootLatched(pairingId: pairingA)
        XCTAssertFalse(isLatched)

        // 3. Pre-ready cache miss / version_mismatch while probe succeeds -> loadOnlineFallback.
        guard case let .openOptimistic(_, _, _, _, _, _, gen3, _) = try await coord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected third openOptimistic")
        }
        let (failTr, _) = try await coord.applyBootEvent(pairingId: pairingA, generation: gen3) {
            $0.handleShellState(status: .failed, uiVersion: "v1_abc", reason: .versionMismatch, generation: gen3)
        }
        XCTAssertEqual(failTr, .fallbackAndClearShell(.offlineVersionMismatch))
        let outcome3 = try await coord.completeOptimisticOpen(pairingId: pairingA, generation: gen3, route: nil)
        guard case let .promoteOnline(_, _, entryURL, _, promo3, _, _) = outcome3 else {
            return XCTFail("Expected promoteOnline fallback, got \(outcome3)")
        }
        XCTAssertEqual(promo3, .loadOnlineFallback)
        XCTAssertEqual(entryURL.absoluteString, "https://lab.example.com/")
    }

    func testOptimisticBootColdUnstampedAndBlockedGating() async throws {
        // Legacy un-stamped shell stays gated behind sequential online probe, then gets stamped on success.
        let unstamped = try makeSavedInstance(pairingId: pairingA, warmedVersion: "v1_abc")
        let cold = try makeSavedInstance(pairingId: pairingB, baseURL: "https://b.example.com", warmedVersion: nil)
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA))
        try creds.save(makeCredentials(pairingId: pairingB, origin: "https://b.example.com"))
        let regStore = try InMemoryRegistryStore(initial: InstanceRegistry(instances: [unstamped, cold]))
        let hello = makeHelloData(uiVersion: "v1_abc")
        let sessionOK = makeSessionResponse()
        let transport = MockHTTPTransport { req in
            req.url.path == "/.well-known/impromptu"
                ? HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: hello)
                : sessionOK
        }
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: creds,
            registryStore: regStore,
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        guard case .awaitOnlineProbe = try await coord.beginOpen(
            pairingId: pairingB,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Cold pairing must await online probe")
        }
        guard case let .awaitOnlineProbe(genA) = try await coord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Unstamped shell must await online probe")
        }
        guard case .openOnline = try await coord.prepareOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true),
            expectedOpenGeneration: genA
        ) else {
            return XCTFail("Expected openOnline")
        }
        guard case .openOptimistic = try await coord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Verified shell should now carry (instanceId, principalHash) and boot optimistically")
        }
    }

    func testOptimisticBootDeviceRevokedAndIdentityMismatchWipeUnder100ms() async throws {
        let uuidA = try XCTUnwrap(UUID(uuidString: pairingA))
        let ownerHash = PrincipalHash.compute("human:owner")
        let bobHash = PrincipalHash.compute("human:bob")
        let helloOK = makeHelloData()

        // 1. deviceRevoked during parallel boot: full 3-tier wipe <= 100 ms, stale ready ignored.
        let revInst = try makeSavedInstance(pairingId: pairingA, queued: 4, shellInstanceId: instanceA, shellPrincipalHash: ownerHash)
        let revCreds = InMemoryCredentialStore()
        try revCreds.save(makeCredentials(pairingId: pairingA, accessExpiresAtMs: baseNowMs - 1_000))
        let revPart = MockPartitionManager()
        let revCoord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: MockHTTPTransport { req in
                if req.url.path == "/.well-known/impromptu" {
                    return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloOK)
                }
                return HTTPResponse(
                    statusCode: 401,
                    headers: ["Content-Type": "application/json"],
                    body: Data("{\"ok\":false,\"code\":\"device_revoked\"}".utf8)
                )
            }),
            credentialStore: revCreds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [revInst])),
            partitionManager: revPart,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        guard case let .openOptimistic(_, _, _, _, _, _, revGen, _) = try await revCoord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected openOptimistic")
        }
        let revStart = ProcessInfo.processInfo.systemUptime
        let revOutcome = try await revCoord.completeOptimisticOpen(pairingId: pairingA, generation: revGen, route: nil)
        let revElapsedMs = (ProcessInfo.processInfo.systemUptime - revStart) * 1_000.0
        XCTAssertLessThanOrEqual(revElapsedMs, 100.0)
        guard case let .abort(revReason, revReg, revoked) = revOutcome else {
            return XCTFail("Expected abort on revocation, got \(revOutcome)")
        }
        XCTAssertEqual(revReason, .deviceRevoked)
        XCTAssertTrue(revoked)
        XCTAssertEqual(revPart.events, [.detach(pairingA), .removeStore(uuidA)])
        XCTAssertNil(try revCreds.load(pairingId: pairingA))
        XCTAssertTrue(revReg.instances.isEmpty)
        let (lateRevReady, _) = try await revCoord.applyBootEvent(pairingId: pairingA, generation: revGen) {
            $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: revGen)
        }
        XCTAssertEqual(lateRevReady, .none)

        // 2. instance_id mismatch: tears down + wipes scoped store <= 100 ms, sends zero auth requests, blocks behind Identity changed.
        let spoofedHello = makeHelloData(instanceId: "inst_server_b")
        let idTransport = MockHTTPTransport { _ in
            HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: spoofedHello)
        }
        let idCreds = InMemoryCredentialStore()
        try idCreds.save(makeCredentials(pairingId: pairingA))
        let idPart = MockPartitionManager()
        let idCoord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: idTransport),
            credentialStore: idCreds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [revInst])),
            partitionManager: idPart,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        guard case let .openOptimistic(_, _, _, _, _, _, idGen, _) = try await idCoord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected openOptimistic")
        }
        let idStart = ProcessInfo.processInfo.systemUptime
        let idOutcome = try await idCoord.completeOptimisticOpen(pairingId: pairingA, generation: idGen, route: nil)
        XCTAssertLessThanOrEqual((ProcessInfo.processInfo.systemUptime - idStart) * 1_000.0, 100.0)
        guard case let .abort(idReason, idReg, idRevoked) = idOutcome else {
            return XCTFail("Expected abort on instance_id mismatch, got \(idOutcome)")
        }
        XCTAssertEqual(idReason, .identityMismatch)
        XCTAssertFalse(idRevoked)
        XCTAssertEqual(idTransport.requests.map(\.url.path), ["/.well-known/impromptu"])
        XCTAssertEqual(idPart.events, [.detach(pairingA), .removeStore(uuidA)])
        XCTAssertNil(idReg.instance(forPairingId: pairingA)?.offlineShell)
        XCTAssertEqual(idReg.instance(forPairingId: pairingA)?.queuedOutboxCount, 0)
        let (lateIdReady, _) = try await idCoord.applyBootEvent(pairingId: pairingA, generation: idGen) {
            $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: idGen)
        }
        XCTAssertEqual(lateIdReady, .none)
        guard case let .fallback(reopenReason, _, _) = try await idCoord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Blocked pairing must stay behind Identity changed")
        }
        XCTAssertEqual(reopenReason, .identityMismatch)

        // 3. principalHash mismatch on session mint AND on pre-stamped offlineShell wipe scoped store <= 100 ms.
        let bobSession = makeSessionResponse(principal: "human:bob")
        let phCreds = InMemoryCredentialStore()
        try phCreds.save(makeCredentials(pairingId: pairingA))
        let phPart = MockPartitionManager()
        let phCoord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: MockHTTPTransport { req in
                req.url.path == "/.well-known/impromptu"
                    ? HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloOK)
                    : bobSession
            }),
            credentialStore: phCreds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [revInst])),
            partitionManager: phPart,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        guard case let .openOptimistic(_, _, _, _, _, _, phGen, _) = try await phCoord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected openOptimistic")
        }
        let phStart = ProcessInfo.processInfo.systemUptime
        let phOutcome = try await phCoord.completeOptimisticOpen(pairingId: pairingA, generation: phGen, route: nil)
        XCTAssertLessThanOrEqual((ProcessInfo.processInfo.systemUptime - phStart) * 1_000.0, 100.0)
        guard case let .abort(phReason, phReg, _) = phOutcome else {
            return XCTFail("Expected abort on principalHash mismatch, got \(phOutcome)")
        }
        XCTAssertEqual(phReason, .identityMismatch)
        XCTAssertEqual(phPart.events, [.detach(pairingA), .removeStore(uuidA)])
        XCTAssertNil(phReg.instance(forPairingId: pairingA)?.offlineShell)

        let badShellInst = try makeSavedInstance(pairingId: pairingA, queued: 2, shellInstanceId: instanceA, shellPrincipalHash: bobHash)
        let badShellPart = MockPartitionManager()
        let badShellCreds = InMemoryCredentialStore()
        try badShellCreds.save(makeCredentials(pairingId: pairingA))
        let badShellCoord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: MockHTTPTransport { _ in throw HTTPTransportError.offline("unused") }),
            credentialStore: badShellCreds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [badShellInst])),
            partitionManager: badShellPart,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        guard case let .fallback(badReason, badReg, _) = try await badShellCoord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Mismatched shell principalHash must fail closed before mounting")
        }
        XCTAssertEqual(badReason, .identityMismatch)
        XCTAssertEqual(badShellPart.events, [.detach(pairingA), .removeStore(uuidA)])
        XCTAssertNil(badReg.instance(forPairingId: pairingA)?.offlineShell)
    }

    func testOptimisticBootOnline401PreservesOutboxAndTransient5xxStaysOffline() async throws {
        let uuidA = try XCTUnwrap(UUID(uuidString: pairingA))
        let ownerHash = PrincipalHash.compute("human:owner")
        let inst = try makeSavedInstance(pairingId: pairingA, queued: 6, shellInstanceId: instanceA, shellPrincipalHash: ownerHash)
        let helloOK = makeHelloData()

        // 1. Transient HTML 502 on discovery, 503 on session, and timeout all stay offline with zero wipe.
        let transport = MockHTTPTransport { _ in
            HTTPResponse(statusCode: 502, headers: ["Content-Type": "text/html"], body: Data("<html>Bad Gateway</html>".utf8))
        }
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA))
        let part = MockPartitionManager()
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: creds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [inst])),
            partitionManager: part,
            nowMs: { [baseNowMs] in baseNowMs }
        )

        for step in 0..<3 {
            if step == 1 {
                transport.setHandler { req in
                    req.url.path == "/.well-known/impromptu"
                        ? HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloOK)
                        : HTTPResponse(statusCode: 503, headers: ["Content-Type": "text/html"], body: Data("<html>Unavailable</html>".utf8))
                }
            } else if step == 2 {
                transport.setHandler { _ in throw HTTPTransportError.timeout("timed out") }
            }
            guard case let .openOptimistic(_, _, _, _, _, _, gen, _) = try await coord.beginOpen(
                pairingId: pairingA,
                mode: .auto,
                route: nil,
                environment: NetworkEnvironment(isSatisfied: true)
            ) else {
                return XCTFail("Expected openOptimistic at step \(step)")
            }
            let outcome = try await coord.completeOptimisticOpen(pairingId: pairingA, generation: gen, route: nil)
            guard case let .stayOffline(reg) = outcome else {
                return XCTFail("Expected stayOffline at step \(step), got \(outcome)")
            }
            XCTAssertEqual(reg.instance(forPairingId: pairingA)?.offlineShell?.warmedUIVersion, "v1_abc")
            XCTAssertEqual(reg.instance(forPairingId: pairingA)?.queuedOutboxCount, 6)
            XCTAssertTrue(part.events.isEmpty)
            // Same generation's ready still reveals cleanly after settling offline.
            let (ready, _) = try await coord.applyBootEvent(pairingId: pairingA, generation: gen) {
                $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: gen)
            }
            XCTAssertEqual(ready, .revealReady(bufferedRoutes: []))
        }

        // 2. Confirmed online 401 refresh expiry clears ONLY HTTP cache + offlineShell, keeping outbox/IDB.
        transport.setHandler { req in
            if req.url.path == "/.well-known/impromptu" {
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloOK)
            }
            if req.url.path == "/api/auth/session" {
                return HTTPResponse(statusCode: 401)
            }
            return HTTPResponse(
                statusCode: 401,
                headers: ["Content-Type": "application/json"],
                body: Data("{\"ok\":false,\"error\":\"refresh token expired\"}".utf8)
            )
        }
        guard case let .openOptimistic(_, _, _, _, _, _, expGen, _) = try await coord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected openOptimistic")
        }
        let expOutcome = try await coord.completeOptimisticOpen(pairingId: pairingA, generation: expGen, route: nil)
        guard case let .abort(reason, expReg, revoked) = expOutcome else {
            return XCTFail("Expected authRequired abort, got \(expOutcome)")
        }
        XCTAssertEqual(reason, .authRequired)
        XCTAssertFalse(revoked)
        XCTAssertEqual(part.events, [.clearHTTPCache(uuidA)])
        XCTAssertNil(expReg.instance(forPairingId: pairingA)?.offlineShell)
        XCTAssertEqual(expReg.instance(forPairingId: pairingA)?.queuedOutboxCount, 6)
        XCTAssertEqual(try creds.load(pairingId: pairingA)?.requiresRepair, true)
    }

    func testRapidInstanceSwitchCancelsPriorGenerationAndBootstrapScriptExposesMemoryWarning() async throws {
        let ownerHash = PrincipalHash.compute("human:owner")
        let instA = try makeSavedInstance(pairingId: pairingA, baseURL: "https://a.example.com", shellInstanceId: instanceA, shellPrincipalHash: ownerHash)
        let instB = try makeSavedInstance(pairingId: pairingB, instanceId: "inst_b", baseURL: "https://b.example.com", shellInstanceId: "inst_b", shellPrincipalHash: ownerHash)
        let creds = InMemoryCredentialStore()
        try creds.save(makeCredentials(pairingId: pairingA, origin: "https://a.example.com"))
        try creds.save(makeCredentials(pairingId: pairingB, origin: "https://b.example.com", instanceId: "inst_b"))
        let helloA = makeHelloData(instanceId: instanceA)
        let helloB = makeHelloData(instanceId: "inst_b")
        let sessA = makeSessionResponse(token: "sess_a")
        let sessB = makeSessionResponse(token: "sess_b")
        let transport = MockHTTPTransport { req in
            if req.url.host == "a.example.com" {
                try await Task.sleep(nanoseconds: 60_000_000)
                return req.url.path == "/.well-known/impromptu"
                    ? HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloA)
                    : sessA
            }
            return req.url.path == "/.well-known/impromptu"
                ? HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: helloB)
                : sessB
        }
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: transport),
            credentialStore: creds,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [instA, instB])),
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        guard case let .openOptimistic(_, _, _, _, _, _, genA, _) = try await coord.beginOpen(
            pairingId: pairingA,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected openOptimistic for A")
        }
        let taskA = Task { [pairingA] in
            try await coord.completeOptimisticOpen(pairingId: pairingA, generation: genA, route: nil)
        }
        try await Task.sleep(nanoseconds: 10_000_000)

        guard case let .openOptimistic(_, _, _, _, _, _, genB, _) = try await coord.beginOpen(
            pairingId: pairingB,
            mode: .auto,
            route: nil,
            environment: NetworkEnvironment(isSatisfied: true)
        ) else {
            return XCTFail("Expected openOptimistic for B")
        }
        let (lateAReady, _) = try await coord.applyBootEvent(pairingId: pairingA, generation: genA) {
            $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: genA)
        }
        XCTAssertEqual(lateAReady, .none)
        _ = try await coord.applyBootEvent(pairingId: pairingB, generation: genB) {
            $0.handleShellState(status: .ready, uiVersion: "v1_abc", reason: nil, generation: genB)
        }
        let outcomeB = try await coord.completeOptimisticOpen(pairingId: pairingB, generation: genB, route: nil)
        let outcomeA = try await taskA.value
        XCTAssertEqual(outcomeA, .cancelled)
        guard case .promoteOnline = outcomeB else {
            return XCTFail("Expected B to promote online, got \(outcomeB)")
        }
        let finalReg = try await coord.currentRegistry()
        XCTAssertEqual(finalReg.activePairingId, pairingB)

        // BridgeEnvelope bootGeneration decoding + bootstrap script memoryWarning & /widget_frame deny-list.
        let genEnv = try BridgeEnvelope.parse(
            data: Data("{\"v\":1,\"id\":\"9\",\"op\":\"offline.reportShellState\",\"args\":{\"status\":\"ready\",\"uiVersion\":\"v1_abc\",\"bootGeneration\":7}}".utf8)
        )
        XCTAssertEqual(
            try ImpHostRequest.decode(genEnv),
            .offlineReportShellState(status: .ready, uiVersion: "v1_abc", reason: nil, bootGeneration: 7)
        )
        let badGenEnv = try BridgeEnvelope.parse(
            data: Data("{\"v\":1,\"id\":\"10\",\"op\":\"offline.reportShellState\",\"args\":{\"status\":\"ready\",\"bootGeneration\":0}}".utf8)
        )
        XCTAssertThrowsError(try ImpHostRequest.decode(badGenEnv))

        let paired = try NormalizedServerURL.parse("https://lab.example.com/imp", requireExplicitScheme: true)
        let script = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "__ch",
            eventToken: "tok",
            enableOfflineBootGuard: true,
            bootGeneration: 7
        )
        XCTAssertTrue(script.contains("const BOOT_GENERATION = 7;"))

        let demoServer = try NormalizedServerURL.parse("http://127.0.0.1:45123", requireExplicitScheme: true)
        let demoScript = ImpHostScripts.makeBootstrapScript(
            pairedServer: demoServer,
            eventChannel: "__demo_ch",
            eventToken: "demo_tok",
            enableOfflineBootGuard: false,
            capabilities: ImpromptuConstants.impHostDemoCapabilities
        )
        XCTAssertTrue(demoScript.contains("\"http://127.0.0.1:45123\""))
        XCTAssertTrue(demoScript.contains("\"switcher.v1\""))
        XCTAssertFalse(demoScript.contains("\"switcher.embed_v1\""))
        XCTAssertTrue(script.contains("\"switcher.embed_v1\""))
        XCTAssertTrue(script.contains("kind === 'switcherDismissed'"))
        XCTAssertTrue(demoScript.contains("\"constraints.v1\""))
        XCTAssertTrue(demoScript.contains("\"status_bar.v1\""))
        XCTAssertFalse(demoScript.contains("\"insets.v1\""))
        XCTAssertFalse(demoScript.contains("\"haptics.v1\""))
        XCTAssertFalse(demoScript.contains("haptics.trigger"))
        XCTAssertFalse(demoScript.contains("\"share.out_v1\""))
        XCTAssertFalse(demoScript.contains("share.out"))
        XCTAssertFalse(demoScript.contains("onIncoming"))
        XCTAssertFalse(demoScript.contains("\"auth.session_v1\""))
        XCTAssertFalse(demoScript.contains("\"offline.shell_warm_v1\""))
        XCTAssertTrue(script.contains("onMemoryWarning:"))
        XCTAssertTrue(script.contains("kind === 'memoryWarning'"))
        XCTAssertTrue(script.contains("'/widget_frame'"))
        XCTAssertTrue(script.contains("'/widget_frame/'"))
    }
    func testUIBundleChannelConfigAndSubdirectoryPagesResolution() throws {
        let validPub = "047a07368b0740275e3c107582829c556834e44b57236b23e1988525729866be"
        let upperPub = validPub.uppercased()

        // Absent or unexpanded Info.plist falls back to the pinned release-feed Ed25519 key.
        let defaulted = UIBundleManager.resolveChannelConfig(infoDictionary: nil)
        XCTAssertEqual(defaulted.defaultManifestURL, ImpromptuConstants.defaultUIBundleManifestURL)
        XCTAssertEqual(defaulted.requiredPublicKeyHex, ImpromptuConstants.defaultUIBundlePublicKeyHex)
        XCTAssertTrue(defaulted.autoCheckEnabled)

        let unexpanded = UIBundleManager.resolveChannelConfig(infoDictionary: [
            ImpromptuConstants.uiBundleManifestURLInfoPlistKey: "$(IMP_UI_BUNDLE_MANIFEST_URL)",
            ImpromptuConstants.uiBundlePublicKeyInfoPlistKey: "$(IMP_UI_BUNDLE_PUBLIC_KEY_HEX)",
        ])
        XCTAssertEqual(unexpanded.defaultManifestURL, ImpromptuConstants.defaultUIBundleManifestURL)
        XCTAssertEqual(unexpanded.requiredPublicKeyHex, ImpromptuConstants.defaultUIBundlePublicKeyHex)
        XCTAssertTrue(unexpanded.autoCheckEnabled)

        // Explicit empty key pin or empty injected default disables OTA (never unsigned).
        let unpinned = UIBundleManager.resolveChannelConfig(infoDictionary: nil, defaultPublicKeyHex: "")
        XCTAssertNil(unpinned.defaultManifestURL)
        XCTAssertNil(unpinned.requiredPublicKeyHex)
        XCTAssertFalse(unpinned.autoCheckEnabled)

        // Pinned release key + default or custom HTTPS GitHub Pages manifest enables signed auto-check.
        let pinnedDefault = UIBundleManager.resolveChannelConfig(infoDictionary: [
            ImpromptuConstants.uiBundlePublicKeyInfoPlistKey: "  \(upperPub)  ",
        ])
        XCTAssertEqual(pinnedDefault.defaultManifestURL, ImpromptuConstants.defaultUIBundleManifestURL)
        XCTAssertEqual(pinnedDefault.requiredPublicKeyHex, validPub)
        XCTAssertTrue(pinnedDefault.autoCheckEnabled)

        let customURL = "https://fork.github.io/impromptu/ui-bundle/ui-bundle-manifest.json"
        let pinnedCustom = UIBundleManager.resolveChannelConfig(infoDictionary: [
            ImpromptuConstants.uiBundleManifestURLInfoPlistKey: customURL,
            ImpromptuConstants.uiBundlePublicKeyInfoPlistKey: validPub,
        ])
        XCTAssertEqual(pinnedCustom.defaultManifestURL, customURL)
        XCTAssertEqual(pinnedCustom.requiredPublicKeyHex, validPub)
        XCTAssertTrue(pinnedCustom.autoCheckEnabled)

        // Explicit empty manifest URL disables auto-check while keeping signature enforcement pinned.
        let disabledFeed = UIBundleManager.resolveChannelConfig(infoDictionary: [
            ImpromptuConstants.uiBundleManifestURLInfoPlistKey: "",
            ImpromptuConstants.uiBundlePublicKeyInfoPlistKey: validPub,
        ])
        XCTAssertNil(disabledFeed.defaultManifestURL)
        XCTAssertEqual(disabledFeed.requiredPublicKeyHex, validPub)
        XCTAssertFalse(disabledFeed.autoCheckEnabled)

        // Cleartext http:// or malformed key pins fail closed.
        let insecureFeed = UIBundleManager.resolveChannelConfig(infoDictionary: [
            ImpromptuConstants.uiBundleManifestURLInfoPlistKey: "http://fork.github.io/impromptu/ui-bundle/ui-bundle-manifest.json",
            ImpromptuConstants.uiBundlePublicKeyInfoPlistKey: validPub,
        ])
        XCTAssertNil(insecureFeed.defaultManifestURL)
        XCTAssertFalse(insecureFeed.autoCheckEnabled)

        let badKey = UIBundleManager.resolveChannelConfig(infoDictionary: [
            ImpromptuConstants.uiBundleManifestURLInfoPlistKey: customURL,
            ImpromptuConstants.uiBundlePublicKeyInfoPlistKey: "not-a-valid-ed25519-key",
        ])
        XCTAssertNil(badKey.defaultManifestURL)
        XCTAssertEqual(badKey.requiredPublicKeyHex, "not-a-valid-ed25519-key")
        XCTAssertFalse(badKey.autoCheckEnabled)

        // Subdirectory GitHub Pages single-origin relative asset resolution & traversal rejection.
        let pagesManifest = try XCTUnwrap(URL(string: ImpromptuConstants.defaultUIBundleManifestURL))
        XCTAssertEqual(
            UIBundleManager.resolveAssetURL(relativePath: "ui/dist/theme.css", manifestURL: pagesManifest)?.absoluteString,
            "https://www.danielsuo.com/impromptu/ui-bundle/ui/dist/theme.css"
        )
        XCTAssertEqual(
            UIBundleManager.resolveAssetURL(relativePath: "plugins/chat/ui/dist/index.js", manifestURL: pagesManifest)?.absoluteString,
            "https://www.danielsuo.com/impromptu/ui-bundle/plugins/chat/ui/dist/index.js"
        )
        XCTAssertNil(UIBundleManager.resolveAssetURL(relativePath: "../ui/dist/theme.css", manifestURL: pagesManifest))
        XCTAssertNil(UIBundleManager.resolveAssetURL(relativePath: "/ui/dist/theme.css", manifestURL: pagesManifest))
        XCTAssertNil(UIBundleManager.resolveAssetURL(relativePath: "demo.sqlite", manifestURL: pagesManifest))

        // Large monotonic patch numbers (e.g. 0.0.1420) parse and compare numerically.
        let vOld = try XCTUnwrap(UIBundleManifest.parseSemver("0.0.4"))
        let vCur = try XCTUnwrap(UIBundleManifest.parseSemver("0.0.1420"))
        let vFuture = try XCTUnwrap(UIBundleManifest.parseSemver("0.0.9999"))
        XCTAssertTrue(vOld < vCur)
        XCTAssertTrue(vCur < vFuture)
        XCTAssertNil(UIBundleManifest.parseSemver("0.0.01420"))
    }

    func testUIBundleUnpinnedAndCrossOriginOverridesFailClosed() async throws {
        XCTAssertLessThanOrEqual(ImpromptuConstants.uiBundleBootTimeoutSeconds, 4.0)

        let expectedPinnedKey = "4e6c295d804eb771587d8c71366f4c627a9428dffdea19aa9abd433b223abb15"
        let defaultCfg = UIBundleManager.resolveChannelConfig(infoDictionary: nil)
        XCTAssertEqual(defaultCfg.requiredPublicKeyHex, expectedPinnedKey)
        XCTAssertEqual(defaultCfg.defaultManifestURL, ImpromptuConstants.defaultUIBundleManifestURL)
        XCTAssertTrue(defaultCfg.autoCheckEnabled)

        let explicitEmptyKey = UIBundleManager.resolveChannelConfig(infoDictionary: [
            ImpromptuConstants.uiBundlePublicKeyInfoPlistKey: "",
        ])
        XCTAssertNil(explicitEmptyKey.requiredPublicKeyHex)
        XCTAssertNil(explicitEmptyKey.defaultManifestURL)
        XCTAssertFalse(explicitEmptyKey.autoCheckEnabled)

        // Bridge rejects any manifestUrl override on uiBundle.check (even HTTPS).
        let overrideEnv = try BridgeEnvelope.parse(body: [
            "v": 1,
            "id": "1",
            "op": "uiBundle.check",
            "args": ["manifestUrl": "https://paired.example.com/ui-bundle/ui-bundle-manifest.json"],
        ])
        XCTAssertThrowsError(try ZoneARequest.decode(overrideEnv))

        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-ios-ota-sec-\(UUID().uuidString)")
        let bundled = tmp.appendingPathComponent("bundled", isDirectory: true)
        let bundledWWW = tmp.appendingPathComponent("bundled-www", isDirectory: true)
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        try FileManager.default.createDirectory(at: bundled.appendingPathComponent("ui/dist"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: bundledWWW, withIntermediateDirectories: true)
        try Data("<!doctype html>bundled".utf8).write(to: bundledWWW.appendingPathComponent("index.html"))
        defer { try? FileManager.default.removeItem(at: tmp) }

        let (bMan, bFiles) = try Self.makeTestUIBundlePack(version: "v1-bundled", css: ":root{--v:1;}", signingKey: nil)
        try bMan.write(to: bundled.appendingPathComponent("ui-bundle-manifest.json"))
        for (rel, data) in bFiles { try data.write(to: bundled.appendingPathComponent(rel)) }

        let zoneA = ["www/index.html": Data("<!doctype html>ota".utf8)]
        let (unsignedMan, unsignedFiles) = try Self.makeTestUIBundlePack(
            version: "v2-unsigned",
            css: ":root{--v:2;}",
            signingKey: nil,
            extraFiles: zoneA
        )
        let (signedMan, signedFiles) = try Self.makeTestUIBundlePack(
            version: "v2-signed",
            css: ":root{--v:2;}",
            signingKey: signingKey,
            extraFiles: zoneA
        )
        let baseURL = "https://releases.example.com/ui-bundle"
        let feedURL = "\(baseURL)/ui-bundle-manifest.json"
        let pairedURL = "https://paired.example.com/ui-bundle/ui-bundle-manifest.json"
        let fetcher = ConditionalMockUIBundleFetcher()
        await fetcher.setManifest(url: feedURL, stub: .response(data: unsignedMan, etag: nil))
        await fetcher.setAssets(baseURL: baseURL, files: unsignedFiles)
        await fetcher.setManifest(url: pairedURL, stub: .response(data: signedMan, etag: nil))
        await fetcher.setAssets(baseURL: "https://paired.example.com/ui-bundle", files: signedFiles)

        // Unpinned manager (requiredPublicKeyHex == nil) must fail closed with zero network fetches.
        let unpinnedMgr = UIBundleManager(
            appSupportURL: support,
            bundledURL: bundled,
            bundledZoneAURL: bundledWWW,
            appVersion: "0.0.1",
            requiredPublicKeyHex: nil,
            defaultManifestURL: feedURL,
            fetcher: fetcher
        )
        let unpinnedRes = await unpinnedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(unpinnedRes.outcome, .rejected)
        let unpinnedReqs = await fetcher.manifestRequests()
        XCTAssertEqual(unpinnedReqs.count, 0)
        let unpinnedRoot = await unpinnedMgr.resolveZoneARoot(bundledFallback: bundledWWW)
        XCTAssertEqual(unpinnedRoot.source, .bundled)
        XCTAssertEqual(unpinnedRoot.rootURL, bundledWWW.standardizedFileURL)

        // Pinned manager rejects cross-origin paired-host manifestUrl override with zero fetches.
        let pinnedSupport = tmp.appendingPathComponent("support-pinned", isDirectory: true)
        let pinnedFetcher = ConditionalMockUIBundleFetcher()
        await pinnedFetcher.setManifest(url: feedURL, stub: .response(data: signedMan, etag: "\"e1\""))
        await pinnedFetcher.setAssets(baseURL: baseURL, files: signedFiles)
        await pinnedFetcher.setManifest(url: pairedURL, stub: .response(data: signedMan, etag: "\"e2\""))
        await pinnedFetcher.setAssets(baseURL: "https://paired.example.com/ui-bundle", files: signedFiles)

        let pinnedMgr = UIBundleManager(
            appSupportURL: pinnedSupport,
            bundledURL: bundled,
            bundledZoneAURL: bundledWWW,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: pinnedFetcher
        )
        let crossOriginRes = await pinnedMgr.checkAndApply(manifestURL: pairedURL, armBootWatchdog: false)
        XCTAssertEqual(crossOriginRes.outcome, .rejected)
        let crossOriginReqs = await pinnedFetcher.manifestRequests()
        XCTAssertEqual(crossOriginReqs.count, 0)

        // Manager with no configured defaultManifestURL rejects arbitrary override with zero fetches.
        let noFeedMgr = UIBundleManager(
            appSupportURL: tmp.appendingPathComponent("support-nofeed", isDirectory: true),
            bundledURL: bundled,
            bundledZoneAURL: bundledWWW,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: nil,
            fetcher: pinnedFetcher
        )
        let noFeedOverride = await noFeedMgr.checkAndApply(manifestURL: pairedURL, armBootWatchdog: false)
        XCTAssertEqual(noFeedOverride.outcome, .rejected)
        let noFeedReqs = await pinnedFetcher.manifestRequests()
        XCTAssertEqual(noFeedReqs.count, 0)

        // Legacy persisted paired-host manifest_url is reset to defaultManifestURL on bootstrap,
        // and reopening an active OTA release without a pinned key falls back to Bundle.main/www.
        let okRes = await pinnedMgr.checkAndApply(armBootWatchdog: false)
        XCTAssertEqual(okRes.outcome, .updated)
        let stateURL = pinnedSupport.appendingPathComponent("ui-bundles/state.json")
        var stateObj = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: stateURL)) as? [String: Any]
        )
        stateObj["manifest_url"] = pairedURL
        stateObj.removeValue(forKey: "last_default_manifest_url")
        try JSONSerialization.data(withJSONObject: stateObj, options: [.sortedKeys]).write(to: stateURL)

        let migratedMgr = UIBundleManager(
            appSupportURL: pinnedSupport,
            bundledURL: bundled,
            bundledZoneAURL: bundledWWW,
            appVersion: "0.0.1",
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL,
            fetcher: pinnedFetcher
        )
        let migratedStatus = try await migratedMgr.prepare()
        XCTAssertEqual(migratedStatus.manifestURL, feedURL)

        let reopenedUnpinned = UIBundleManager(
            appSupportURL: pinnedSupport,
            bundledURL: bundled,
            bundledZoneAURL: bundledWWW,
            appVersion: "0.0.1",
            requiredPublicKeyHex: nil,
            defaultManifestURL: feedURL,
            fetcher: pinnedFetcher
        )
        let reopenedRoot = await reopenedUnpinned.resolveZoneARoot(bundledFallback: bundledWWW)
        XCTAssertEqual(reopenedRoot.source, .bundled)
        XCTAssertEqual(reopenedRoot.rootURL, bundledWWW.standardizedFileURL)
    }

    // MARK: - W4d Direct-Store v2 Discovery, Hash-Only Pairing & Feedback

    func testDiscoveryHandshakeV2PairExchangeFallbackAndHashOnlyPairing() async throws {
        // 1. DiscoveryHandshake v2 role + store_api_prefix + none sentinels.
        let v2Data = Data("""
        {
          "service": "impromptu",
          "role": "store",
          "instance_id": "\(instanceA)",
          "display_name": "Direct Store",
          "protocol_version": 2,
          "min_protocol_version": 1,
          "store_api_prefix": "/api/v1",
          "ui_version": "none",
          "asset_manifest_hash": "none",
          "schema_version": 7,
          "min_client_schema": 1,
          "base_path": "",
          "auth_modes": ["device_pair", "bearer"],
          "capabilities": ["store.http_v1"],
          "limits": { "max_blob_bytes": 2097152, "sse_max_gap": 2000 },
          "push": { "enabled": false, "modes": [], "webpush_vapid_pubkey": null },
          "oidc": null
        }
        """.utf8)
        let parsedV2 = try DiscoveryHandshake.parse(data: v2Data).get()
        XCTAssertEqual(parsedV2.role, "store")
        XCTAssertEqual(parsedV2.storeApiPrefix, "/api/v1")
        XCTAssertEqual(parsedV2.uiVersion, "none")
        XCTAssertEqual(parsedV2.compatibility, .compatible(negotiatedVersion: 2))
        XCTAssertEqual(parsedV2.cached.role, "store")
        XCTAssertEqual(parsedV2.cached.storeApiPrefix, "/api/v1")

        // 2. Hash-only impromptu://pair#code=...&store=... & /pair#code=...&store=... + ?code= rejection.
        let secret = "Zx9_Qw8-Er7Ty6Ui5Op4As"
        let nativeHash = try ImpromptuURI.parse(
            "impromptu://pair#code=\(secret)&store=https%3A%2F%2Fstore.example.ts.net%2Fimp&iid=\(instanceA)"
        )
        guard case let .pair(_, nativeURL, nativeCode, nativeIid) = nativeHash else {
            return XCTFail("Expected hash-only native pair URI")
        }
        XCTAssertEqual(nativeURL.baseURLString, "https://store.example.ts.net/imp")
        XCTAssertEqual(nativeCode, secret)
        XCTAssertEqual(nativeIid, instanceA)

        let webHashStore = try ImpromptuURI.parse(
            "https://ui.example.ts.net/imp/pair#store=https%3A%2F%2Fstore-b.example.ts.net&code=k7m4p9q2"
        )
        guard case let .pair(_, webStoreURL, webCode, _) = webHashStore else {
            return XCTFail("Expected web pair URI with #store=")
        }
        XCTAssertEqual(webStoreURL.baseURLString, "https://store-b.example.ts.net")
        XCTAssertEqual(webCode, "K7M4-P9Q2")

        let webProxied = try ImpromptuURI.parse(
            "https://ui.example.ts.net/imp/pair#code=\(secret)&store=%2Fimp%2Fstores%2Fteam-a"
        )
        guard case let .pair(_, proxiedURL, _, _) = webProxied else {
            return XCTFail("Expected web pair URI with proxied #store=")
        }
        XCTAssertEqual(proxiedURL.baseURLString, "https://ui.example.ts.net/imp/stores/team-a")

        for bad in [
            "https://ui.example.ts.net/pair?code=\(secret)",
            "https://ui.example.ts.net/pair#code=\(secret)&store=http%3A%2F%2F192.168.1.5%3A7700",
            "impromptu://pair?code=\(secret)#store=https%3A%2F%2Fstore.example.ts.net",
            "impromptu://pair?v=1&url=https://store.example.ts.net&code=\(secret)#store=https%3A%2F%2Fstore.example.ts.net",
            "impromptu://pair#code=K7M4%2DP9Q2&store=https%3A%2F%2Fstore.example.ts.net",
            "impromptu://pair#code=K7M4-P9Q2&store=https%3A%2F%2Fstore.example.ts.net%26iid%3D\(instanceA)",
            "impromptu://pair#code=K7M4-P9Q2&store=https%253A%252F%252Fstore.example.ts.net",
            "impromptu://pair#code=\(secret)",
            "impromptu://pair#code=\(secret)&store=https%3A%2F%2Fstore.example.ts.net&extra=1",
        ] {
            XCTAssertThrowsError(try ImpromptuURI.parse(bad), bad)
        }

        // Reject root-only store_api_prefix "/" in DiscoveryHandshake.
        let slashPrefixData = Data("""
        {
          "service": "impromptu",
          "role": "store",
          "instance_id": "\(instanceA)",
          "display_name": "Store",
          "protocol_version": 2,
          "min_protocol_version": 1,
          "store_api_prefix": "/",
          "ui_version": "none",
          "asset_manifest_hash": "none",
          "schema_version": 2,
          "min_client_schema": 1,
          "base_path": "",
          "auth_modes": ["device_pair"],
          "capabilities": ["store.http_v1"],
          "limits": { "max_blob_bytes": 2097152, "sse_max_gap": 2000 },
          "push": { "enabled": false, "modes": [], "webpush_vapid_pubkey": null },
          "oidc": null
        }
        """.utf8)
        if case .success = DiscoveryHandshake.parse(data: slashPrefixData) {
            XCTFail("Expected store_api_prefix '/' to be rejected")
        }

        // 3. exchangePairing falls back from /api/auth/pair/exchange 404 to /api/v1/auth/pair/exchange.
        let serverURL = try NormalizedServerURL.parse("https://store.example.ts.net", requireExplicitScheme: true)
        let tokenData = makeTokenPairData(access: "acc_v1", refresh: "ref_v1")
        let pairTransport = MockHTTPTransport { req in
            if req.url.path == "/api/auth/pair/exchange" {
                return HTTPResponse(statusCode: 404)
            }
            return HTTPResponse(
                statusCode: 200,
                headers: ["Content-Type": "application/json"],
                body: tokenData
            )
        }
        let apiClient = ImpromptuAPIClient(transport: pairTransport)
        let pair = try await apiClient.exchangePairing(
            serverURL: serverURL,
            expectedInstanceId: instanceA,
            code: "K7M4-P9Q2",
            deviceLabel: "iPhone"
        )
        XCTAssertEqual(pairTransport.requests.map(\.url.path), ["/api/auth/pair/exchange", "/api/v1/auth/pair/exchange"])
        XCTAssertEqual(pair.accessToken, "acc_v1")
    }

    func testFeedbackRoutesToDirectStoreCommitAndLegacyFallback() async throws {
        // 1. Direct-Store feedback uploads blobs (/api/v1/blobs) and commits PutNode (/api/v1/commit) with zero /api/feedback calls.
        let sampleSha = String(repeating: "ab12cd34", count: 8)
        let directTransport = MockHTTPTransport { req in
            if req.url.path == "/api/v1/blobs" {
                XCTAssertEqual(req.headers[StoreHttpProtocol.protocolVersionHeader], "2")
                XCTAssertEqual(req.headers[StoreHttpProtocol.principalHeader], "human:owner")
                let meta = "{\"sha256\":\"\(sampleSha)\",\"mime_type\":\"image/png\",\"size_bytes\":3,\"created\":true}"
                return HTTPResponse(statusCode: 201, headers: ["Content-Type": "application/json"], body: Data(meta.utf8))
            }
            if req.url.path == "/api/v1/commit" {
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: Data("{\"head_seq\":10}".utf8))
            }
            return HTTPResponse(statusCode: 404)
        }
        let directClient = ImpromptuAPIClient(transport: directTransport)
        let serverURL = try NormalizedServerURL.parse("https://store.example.ts.net", requireExplicitScheme: true)
        let fixedOpId = "11111111-2222-4333-8444-555555555555"
        let okDirect = await directClient.submitFeedback(
            serverURL: serverURL,
            accessToken: "tok-1",
            summary: "Direct feedback title\nBody details",
            idempotencyKey: fixedOpId,
            principal: "human:owner",
            createdAtMs: 1_700_000_123_456,
            useDirectStore: true,
            attachments: [ImpromptuAPIClient.FeedbackBlobAttachment(data: Data([1, 2, 3]), filename: "shot.png", mimeType: "image/png")]
        )
        XCTAssertTrue(okDirect)
        let directPaths = directTransport.requests.map(\.url.path)
        XCTAssertEqual(directPaths, ["/api/v1/blobs", "/api/v1/commit"])
        XCTAssertFalse(directPaths.contains("/api/feedback"))

        let commitBody = try XCTUnwrap(directTransport.requests.last(where: { $0.url.path == "/api/v1/commit" })?.body)
        let commitJSON = try JSONValue.parse(data: commitBody, rejectTier1Keys: true)
        let commitObj = try XCTUnwrap(commitJSON.objectValue)
        XCTAssertEqual(commitObj["client_op_id"]?.stringValue, fixedOpId)
        let putNode = try XCTUnwrap(commitObj["ops"]?.arrayValue?.first?.objectValue?["PutNode"]?.objectValue)
        XCTAssertEqual(putNode["id"]?.stringValue, "fb-\(fixedOpId)")
        XCTAssertEqual(putNode["tags"]?.arrayValue?.compactMap(\.stringValue), ["feedback", "status:open", "feedback_record", "has-attachments"])
        let nodeBody = try XCTUnwrap(putNode["body"]?.objectValue)
        XCTAssertEqual(nodeBody["created_ms"]?.safeInt64Value, 1_700_000_123_456)
        XCTAssertEqual(nodeBody["updated_ms"]?.safeInt64Value, 1_700_000_123_456)
        XCTAssertEqual(nodeBody["status"]?.stringValue, "open")

        // 2. PairingCoordinator routes Direct-Store v2 instances directly to /api/v1/commit without calling /api/feedback,
        //    and routes legacy v1 instances to /api/feedback.
        let coordTransport = MockHTTPTransport { req in
            if req.url.path == "/api/v1/commit" {
                return HTTPResponse(statusCode: 200, body: Data("{\"head_seq\":11}".utf8))
            }
            if req.url.path == "/api/feedback" {
                return HTTPResponse(statusCode: 200, body: Data("{\"ok\":true}".utf8))
            }
            return HTTPResponse(statusCode: 404)
        }
        let credStore = InMemoryCredentialStore()
        try credStore.save(makeCredentials(pairingId: pairingA, origin: "https://store.example.ts.net"))
        try credStore.save(makeCredentials(pairingId: pairingB, origin: "https://legacy.example.com"))

        var instDirect = try makeSavedInstance(pairingId: pairingA, baseURL: "https://store.example.ts.net")
        instDirect.handshake = CachedHandshake(
            protocolVersion: 2,
            minProtocolVersion: 1,
            uiVersion: "none",
            authModes: ["device_pair"],
            capabilities: ["store.http_v1"],
            role: "store",
            storeApiPrefix: "/api/v1"
        )
        let instLegacy = try makeSavedInstance(pairingId: pairingB, baseURL: "https://legacy.example.com")
        let regStore = try InMemoryRegistryStore(initial: InstanceRegistry(activePairingId: pairingA, instances: [instDirect, instLegacy]))
        let coord = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: coordTransport),
            credentialStore: credStore,
            registryStore: regStore,
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        let sentDirect = await coord.submitIssueReportToServer(pairingId: pairingA, summary: "Store bug")
        XCTAssertTrue(sentDirect)
        let sentLegacy = await coord.submitIssueReportToServer(pairingId: pairingB, summary: "Legacy bug")
        XCTAssertTrue(sentLegacy)
        XCTAssertEqual(coordTransport.requests.map(\.url.path), ["/api/v1/commit", "/api/feedback"])

        // 3. Direct-Store feedback rejects 202 Accepted and 200 missing head_seq.
        let badDirectClient202 = ImpromptuAPIClient(transport: MockHTTPTransport { _ in
            HTTPResponse(statusCode: 202, body: Data("{\"head_seq\":12}".utf8))
        })
        let rejected202 = await badDirectClient202.submitFeedback(
            serverURL: serverURL,
            accessToken: "tok-1",
            summary: "Pending",
            idempotencyKey: fixedOpId,
            createdAtMs: 1_700_000_123_456,
            useDirectStore: true
        )
        XCTAssertFalse(rejected202)
        let badDirectClientNoSeq = ImpromptuAPIClient(transport: MockHTTPTransport { _ in
            HTTPResponse(statusCode: 200, body: Data("{\"ok\":true}".utf8))
        })
        let rejectedNoSeq = await badDirectClientNoSeq.submitFeedback(
            serverURL: serverURL,
            accessToken: "tok-1",
            summary: "No seq",
            idempotencyKey: fixedOpId,
            createdAtMs: 1_700_000_123_456,
            useDirectStore: true
        )
        XCTAssertFalse(rejectedNoSeq)
    }

    func testSpaceIdValidationAndInstanceRouteStoreDeepLinks() throws {
        let validSpaces = [
            "team-core",
            "default",
            "personal",
            "a",
            "0",
            "s_1.2-3",
            "team.core",
            "a" + String(repeating: "b", count: 63),
        ]
        let invalidSpaces = [
            "all",
            "",
            "   ",
            "a" + String(repeating: "b", count: 64),
            "Team-Core",
            "TEAM",
            ".team",
            "_team",
            "-team",
            ".",
            "..",
            "/",
            "\\",
            ":",
            "?",
            "#",
            "a/b",
            "a\\b",
            "a:b",
            "a?b",
            "a#b",
            "../x",
            "café",
            "a\u{0301}",
            "a" + String(repeating: "b", count: 62) + "é",
        ]

        for space in validSpaces {
            XCTAssertTrue(Identifiers.isValidSpaceId(space), "expected valid space \(space)")
        }
        for bad in invalidSpaces + [" team-core ", "team-core ", " team-core", "team core"] {
            XCTAssertFalse(Identifiers.isValidSpaceId(bad), "expected invalid space \(bad.debugDescription)")
        }

        // Single-store parity: omitted and null store preserve identical JSON and URLs.
        let omitted = try InstanceRoute.fromJSONValue(.object([
            "view": .string("chat"),
            "channel": .string("ops"),
            "thread": .string("t1"),
        ]))
        let explicitNull = try InstanceRoute.fromJSONValue(.object([
            "store": .null,
            "view": .string("chat"),
            "channel": .string("ops"),
            "thread": .string("t1"),
        ]))
        let expectedNoStoreJSON: JSONValue = .object([
            "view": .string("chat"),
            "channel": .string("ops"),
            "thread": .string("t1"),
        ])
        XCTAssertNil(omitted.store)
        XCTAssertNil(explicitNull.store)
        XCTAssertEqual(omitted, explicitNull)
        XCTAssertEqual(omitted.toJSONValue(), expectedNoStoreJSON)
        XCTAssertEqual(explicitNull.toJSONValue(), expectedNoStoreJSON)

        for space in validSpaces {
            let direct = try InstanceRoute(view: "chat", store: space)
            XCTAssertEqual(direct.store, space)
            let parsed = try InstanceRoute.fromJSONValue(.object([
                "store": .string(space),
                "view": .string("chat"),
            ]))
            XCTAssertEqual(parsed, direct)
            XCTAssertEqual(parsed.toJSONValue(), .object([
                "store": .string(space),
                "view": .string("chat"),
            ]), "expected valid space \(space) to round-trip")
        }

        let trimmedRoute = try InstanceRoute.fromJSONValue(.object([
            "store": .string("  team-core\n"),
            "view": .string("chat"),
            "channel": .string("ops"),
            "thread": .string("t1"),
        ]))
        XCTAssertEqual(trimmedRoute.store, "team-core")
        XCTAssertEqual(
            trimmedRoute,
            try InstanceRoute(view: "chat", channel: "ops", thread: "t1", store: " team-core ")
        )
        XCTAssertEqual(trimmedRoute.toJSONValue(), .object([
            "store": .string("team-core"),
            "view": .string("chat"),
            "channel": .string("ops"),
            "thread": .string("t1"),
        ]))

        for bad in invalidSpaces {
            XCTAssertThrowsError(try InstanceRoute(view: "chat", store: bad)) { err in
                XCTAssertEqual(err as? URLValidationError, .invalidRouteToken("store"))
            }
            XCTAssertThrowsError(
                try InstanceRoute.fromJSONValue(.object(["store": .string(bad), "view": .string("chat")])),
                "expected invalid store \(bad.debugDescription) to fail"
            ) { err in
                XCTAssertEqual(err as? URLValidationError, .invalidRouteToken("store"))
            }
        }
        for badValue: JSONValue in [.int(1), .bool(true), .array([]), .object([:])] {
            XCTAssertThrowsError(
                try InstanceRoute.fromJSONValue(.object(["store": badValue, "view": .string("chat")]))
            ) { err in
                XCTAssertEqual(err as? URLValidationError, .invalidRouteToken("store"))
            }
        }

        // onlineEntryURL prepends store when present; offlineShellURL stays strictly /shell.html?v=<ver>.
        let rootServer = try NormalizedServerURL.parse("https://lab.example.com")
        let subServer = try NormalizedServerURL.parse("https://lab.example.com/imp")
        XCTAssertEqual(
            rootServer.onlineEntryURL(route: omitted)?.absoluteString,
            "https://lab.example.com/?view=chat&channel=ops&thread=t1"
        )
        XCTAssertEqual(
            rootServer.onlineEntryURL(route: trimmedRoute)?.absoluteString,
            "https://lab.example.com/?store=team-core&view=chat&channel=ops&thread=t1"
        )
        let scopedTasks = try InstanceRoute.fromJSONValue(.object([
            "store": .string("team-core"),
            "view": .string("tasks"),
        ]))
        XCTAssertEqual(
            subServer.onlineEntryURL(route: scopedTasks)?.absoluteString,
            "https://lab.example.com/imp/?store=team-core&view=tasks"
        )
        XCTAssertEqual(
            rootServer.offlineShellURL(warmedUIVersion: "1.2.3")?.absoluteString,
            "https://lab.example.com/shell.html?v=1.2.3"
        )
        XCTAssertEqual(
            subServer.offlineShellURL(warmedUIVersion: "1.2.3")?.absoluteString,
            "https://lab.example.com/imp/shell.html?v=1.2.3"
        )

        // LiveActivityDeepLinkRouter.workbenchEntryURL(for:route:) prepends store and preserves allowsImpHost.
        let needsYouScoped = try InstanceRoute.fromJSONValue(.object([
            "store": .string("team-core"),
            "view": .string("needs_you"),
        ]))
        let needsYouURL = try XCTUnwrap(LiveActivityDeepLinkRouter.workbenchEntryURL(for: subServer, route: needsYouScoped))
        XCTAssertEqual(
            needsYouURL.absoluteString,
            "https://lab.example.com/imp/?store=team-core&view=tasks&tab=global&filter=needs_you"
        )
        XCTAssertTrue(subServer.allowsImpHost(for: needsYouURL))

        let needsYouPlain = try InstanceRoute(view: "needs_you")
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.workbenchEntryURL(for: subServer, route: needsYouPlain)?.absoluteString,
            "https://lab.example.com/imp/?view=tasks&tab=global&filter=needs_you"
        )

        let needsYouThread = try InstanceRoute.fromJSONValue(.object([
            "store": .string("team-core"),
            "view": .string("needs_you"),
            "channel": .string("ops"),
            "thread": .string("msg-9"),
        ]))
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.workbenchEntryURL(for: subServer, route: needsYouThread)?.absoluteString,
            "https://lab.example.com/imp/?store=team-core&view=chat&channel=ops&thread=msg-9"
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.workbenchEntryURL(for: subServer, route: scopedTasks)?.absoluteString,
            "https://lab.example.com/imp/?store=team-core&view=tasks"
        )
        let disallowedView = try InstanceRoute.fromJSONValue(.object([
            "store": .string("team-core"),
            "view": .string("settings"),
        ]))
        XCTAssertNil(LiveActivityDeepLinkRouter.workbenchEntryURL(for: subServer, route: disallowedView))

        // ImpromptuURI open forwards non-empty store and rejects invalid/duplicate store.
        guard case let .open(openIid, openRoute) = try ImpromptuURI.parse(
            "impromptu://open?instance=\(instanceA)&store=team-core&view=chat&channel=ops&thread=msg-123"
        ) else {
            return XCTFail("Expected open URI")
        }
        XCTAssertEqual(openIid, instanceA)
        XCTAssertEqual(openRoute.store, "team-core")
        XCTAssertEqual(openRoute.toJSONValue(), .object([
            "store": .string("team-core"),
            "view": .string("chat"),
            "channel": .string("ops"),
            "thread": .string("msg-123"),
        ]))

        guard case let .open(_, defaultViewRoute) = try ImpromptuURI.parse(
            "impromptu://open?instance=\(instanceA)&store=team-core"
        ) else {
            return XCTFail("Expected open URI")
        }
        XCTAssertEqual(defaultViewRoute.store, "team-core")
        XCTAssertEqual(defaultViewRoute.toJSONValue(), .object([
            "store": .string("team-core"),
            "view": .string("chat"),
        ]))

        guard case let .open(_, emptyStoreRoute) = try ImpromptuURI.parse(
            "impromptu://open?instance=\(instanceA)&store=&view=chat"
        ) else {
            return XCTFail("Expected open URI")
        }
        XCTAssertNil(emptyStoreRoute.store)
        XCTAssertEqual(emptyStoreRoute.toJSONValue(), .object(["view": .string("chat")]))

        for badQuery in [
            "store=%20%20",
            "store=all",
            "store=../x",
            "store=Team-Core",
            "store=a%2Fb",
            "store=a:b",
            "store=a&store=b",
        ] {
            XCTAssertThrowsError(
                try ImpromptuURI.parse("impromptu://open?instance=\(instanceA)&\(badQuery)&view=chat"),
                "expected open URI with \(badQuery) to fail"
            )
        }
    }

    func testStaticUIHostProxiedStoreDiscoveryAuthSessionFeedbackPushAndFrameGuard() async throws {
        // 1. StaticUiHost sandboxed frame paths (/imp-frame.html & /frame/*) never receive ImpHost.
        let hostURL = try NormalizedServerURL.parse("https://box.tail1234.ts.net/imp", requireExplicitScheme: true)
        XCTAssertFalse(hostURL.allowsImpHost(for: URL(string: "https://box.tail1234.ts.net/imp/imp-frame.html")!))
        XCTAssertFalse(hostURL.allowsImpHost(for: URL(string: "https://box.tail1234.ts.net/imp/frame/card.html")!))
        XCTAssertFalse(hostURL.allowsImpHost(for: URL(string: "https://box.tail1234.ts.net/imp/api/frame/cap1")!))
        XCTAssertTrue(hostURL.allowsImpHost(for: URL(string: "https://box.tail1234.ts.net/imp/shell.html?v=0.0.1")!))

        XCTAssertEqual(StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: "/stores/default/api/v1"), "/stores/default")
        XCTAssertEqual(StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: "/api/v1"), "")
        XCTAssertEqual(StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: "/stores/../api/v1"), "")
        XCTAssertNil(StoreHttpProtocol.normalizeProxiedStoreMountPrefix("/stores/.."))
        XCTAssertTrue(StoreHttpProtocol.acceptsOutboxStoreId("default", forDirectStoreApiPrefix: "/stores/default/api/v1"))
        XCTAssertTrue(StoreHttpProtocol.acceptsOutboxStoreId("team-a", forDirectStoreApiPrefix: "/stores/team-a/api/v1"))
        XCTAssertTrue(StoreHttpProtocol.acceptsOutboxStoreId("default", forDirectStoreApiPrefix: "/stores/team-a/api/v1"))
        XCTAssertFalse(StoreHttpProtocol.acceptsOutboxStoreId("team-b", forDirectStoreApiPrefix: "/stores/default/api/v1"))
        XCTAssertFalse(StoreHttpProtocol.acceptsOutboxStoreId("team-b", forDirectStoreApiPrefix: "/api/v1"))

        // 2. Full StaticUiHost + /stores/default lifecycle under /imp: probe, pair, session (with
        //    Path=/imp/stores/default/), token refresh, Direct-Store feedback commit, headless NSE
        //    refresh + push delta, and device revoke.
        let uiHello = Data("""
        {
          "service": "impromptu",
          "role": "ui",
          "protocol_version": 2,
          "min_protocol_version": 1,
          "ui_version": "0.0.1-s6",
          "asset_manifest_hash": "7952e520bfe03d24",
          "base_path": "/imp",
          "stores": [{"id": "default", "url": "/imp/stores/default", "proxied": true}]
        }
        """.utf8)
        let storeHello = Data("""
        {
          "service": "impromptu",
          "role": "store",
          "instance_id": "\(instanceA)",
          "display_name": "Studio",
          "protocol_version": 2,
          "min_protocol_version": 1,
          "store_api_prefix": "/api/v1",
          "ui_version": "none",
          "asset_manifest_hash": "none",
          "schema_version": 3,
          "min_client_schema": 1,
          "base_path": "",
          "auth_modes": ["device_pair", "oidc"],
          "capabilities": ["auth.device", "auth.oidc", "store.v1"],
          "limits": {"max_blob_bytes": 1048576, "sse_max_gap": 256},
          "push": {"enabled": true, "modes": ["e2ee", "wake"], "webpush_vapid_pubkey": null},
          "oidc": {
            "issuer_url": "https://idp.example.com",
            "client_id": "imp-ios",
            "authorization_endpoint": "https://idp.example.com/authorize",
            "start_endpoint": "/api/auth/oidc/start",
            "callback_endpoint": "/imp/stores/default/api/auth/oidc/callback",
            "exchange_endpoint": "/stores/default/api/auth/oidc/exchange"
          }
        }
        """.utf8)
        let sessionResp = makeSessionResponse(token: "sess_proxied", path: "/imp/stores/default/", secure: true)
        let pairResp = makeTokenPairData(deviceId: "dev_s6", access: "acc_s6", refresh: "ref_s6")
        let refreshedResp = makeTokenPairData(deviceId: "dev_s6", access: "acc_s6_2", refresh: "ref_s6_2")
        let iid = instanceA

        let transport = MockHTTPTransport { req in
            switch (req.method, req.url.path) {
            case (.get, "/imp/.well-known/impromptu"):
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: uiHello)
            case (.get, "/imp/stores/default/.well-known/impromptu"):
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: storeHello)
            case (.post, "/imp/stores/default/api/auth/pair/exchange"):
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: pairResp)
            case (.post, "/imp/stores/default/api/auth/session"):
                return sessionResp
            case (.post, "/imp/stores/default/api/auth/token"):
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: refreshedResp)
            case (.post, "/imp/stores/default/api/v1/commit"):
                return HTTPResponse(
                    statusCode: 200,
                    headers: ["Content-Type": "application/json"],
                    body: Data("{\"head_seq\":7,\"deduped\":false}".utf8)
                )
            case (.get, "/imp/stores/default/api/push/delta"):
                let delta = """
                {"v":1,"instance_id":"\(iid)","store_id":"default","store_uid":"uid_1","schema_version":3,"since_seq":0,"head_seq":7,"next_since":7,"has_more":false,"badges":{"unread":1,"mentions":0,"waiting":0,"decide":0,"needs_you":1},"messages":[],"threads":[],"inbox":[],"brief":[],"events":[]}
                """
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: Data(delta.utf8))
            case (.delete, "/imp/stores/default/api/auth/devices/dev_s6"):
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: Data("{\"ok\":true}".utf8))
            default:
                return HTTPResponse(statusCode: 404)
            }
        }

        let apiClient = ImpromptuAPIClient(transport: transport)
        let credStore = InMemoryCredentialStore()
        let regStore = try InMemoryRegistryStore()
        let coordinator = PairingCoordinator(
            apiClient: apiClient,
            credentialStore: credStore,
            registryStore: regStore,
            partitionManager: MockPartitionManager(),
            nowMs: { [baseNowMs] in baseNowMs }
        )

        let probe = await coordinator.probeServer(rawBaseURL: "https://box.tail1234.ts.net/imp/")
        guard case let .ok(probedBase, hs) = probe else {
            return XCTFail("Expected .ok probe, got \(probe)")
        }
        XCTAssertEqual(probedBase, "https://box.tail1234.ts.net/imp")
        XCTAssertEqual(hs.storeApiPrefix, "/stores/default/api/v1")
        XCTAssertEqual(hs.storeMountPrefix, "/stores/default")
        XCTAssertTrue(hs.isDirectStore)
        XCTAssertEqual(hs.uiVersion, "0.0.1-s6")
        XCTAssertEqual(hs.assetManifestHash, "7952e520bfe03d24")
        XCTAssertEqual(hs.oidc?["start_endpoint"]?.stringValue, "/imp/stores/default/api/auth/oidc/start")
        XCTAssertEqual(hs.oidc?["callback_endpoint"]?.stringValue, "/imp/stores/default/api/auth/oidc/callback")
        XCTAssertEqual(hs.oidc?["exchange_endpoint"]?.stringValue, "/imp/stores/default/api/auth/oidc/exchange")

        let exchanged = try await coordinator.exchangePairing(
            pairingId: pairingA,
            serverURL: hostURL,
            expectedInstanceId: instanceA,
            code: "K7M4-P9Q2",
            deviceLabel: "iPhone"
        )
        XCTAssertEqual(exchanged.deviceId, "dev_s6")

        let savedInst = SavedInstance(
            pairingId: pairingA,
            instanceId: instanceA,
            baseURL: hostURL.baseURLString,
            displayName: hs.displayName,
            alias: nil,
            lastConnectedAtMs: baseNowMs,
            lastActiveAtMs: baseNowMs,
            handshake: hs.cached,
            offlineShell: nil,
            queuedOutboxCount: 0,
            unreadCount: 0
        )
        _ = try await coordinator.saveRegistry(InstanceRegistry(activePairingId: pairingA, instances: [savedInst]))

        let sess = try await coordinator.ensureSession(pairingId: pairingA, forceRefresh: true)
        guard case let .refreshed(minted) = sess else {
            return XCTFail("Expected refreshed session, got \(sess)")
        }
        XCTAssertEqual(minted.cookie.path, "/imp/stores/default/")

        let submitted = await coordinator.submitIssueReportToServer(pairingId: pairingA, summary: "S6 smoke ok")
        XCTAssertTrue(submitted)
        XCTAssertFalse(transport.requests.contains { $0.url.path.hasSuffix("/api/feedback") })

        // Headless NSE refresh + wake delta fetch against /imp/stores/default/api/{auth/token,push/delta}.
        let tmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("imp-s6-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }
        let cache = AppGroupDeltaCache(rootURL: tmpDir)
        try cache.upsertProfile(PairingBackgroundProfile(
            pairingId: pairingA,
            instanceId: instanceA,
            baseURL: hostURL.baseURLString,
            localLabel: "Studio",
            principalHash: PrincipalHash.compute("human:owner"),
            deviceId: "dev_s6",
            pushMode: .wake,
            pushEnabled: true,
            storeId: "default",
            storeApiPrefix: hs.storeApiPrefix,
            updatedAtMs: baseNowMs
        ))
        let nseProvider = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: apiClient,
            cache: cache,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        let rotated = try await nseProvider.validCredentials(
            pairingId: pairingA,
            serverURL: hostURL,
            expectedInstanceId: instanceA,
            forceRefresh: true
        )
        XCTAssertEqual(rotated.accessToken, "acc_s6_2")

        let fetcher = BackgroundDeltaFetcher(
            transport: transport,
            tokenProvider: nseProvider,
            cache: cache,
            nowMs: { [baseNowMs] in baseNowMs }
        )
        let deltaOut = await fetcher.fetch(
            pairingId: pairingA,
            trigger: .nseWake,
            environment: NetworkEnvironment(isSatisfied: true),
            skipFullPayloadSync: true
        )
        guard case .staged = deltaOut else {
            return XCTFail("Expected .staged delta on proxied store, got \(deltaOut)")
        }

        let disconnected = try await coordinator.disconnect(pairingId: pairingA, attemptServerRevoke: true)
        XCTAssertTrue(disconnected.serverRevoked)

        // 3. Fail-closed: cross-origin-only stores[] makes zero cross-origin fetches, and nested role="ui" rejects loops.
        let crossTransport = MockHTTPTransport { _ in
            HTTPResponse(
                statusCode: 200,
                headers: ["Content-Type": "application/json"],
                body: Data("""
                {"service":"impromptu","role":"ui","protocol_version":1,"min_protocol_version":1,"ui_version":"1.0","asset_manifest_hash":"abcd1234","base_path":"","stores":[{"id":"ext","url":"https://other.tail1234.ts.net","proxied":false}]}
                """.utf8)
            )
        }
        let crossProbe = await ImpromptuAPIClient(transport: crossTransport).probeServer(rawBaseURL: "https://cdn.tail1234.ts.net")
        if case .unreachable = crossProbe {
            XCTAssertEqual(crossTransport.requests.count, 1)
        } else {
            XCTFail("Expected cross-origin-only UI host probe to fail closed, got \(crossProbe)")
        }

        let loopTransport = MockHTTPTransport { _ in
            HTTPResponse(
                statusCode: 200,
                headers: ["Content-Type": "application/json"],
                body: Data("""
                {"service":"impromptu","role":"ui","protocol_version":1,"min_protocol_version":1,"ui_version":"1.0","asset_manifest_hash":"abcd1234","base_path":"","stores":[{"id":"default","url":"/stores/default","proxied":true}]}
                """.utf8)
            )
        }
        let loopProbe = await ImpromptuAPIClient(transport: loopTransport).probeServer(rawBaseURL: "https://loop.tail1234.ts.net")
        if case let .unreachable(_, err, _, _) = loopProbe {
            XCTAssertTrue(err.contains("nested UI host"), "unexpected error: \(err)")
        } else {
            XCTFail("Expected nested UI host probe to fail closed, got \(loopProbe)")
        }

        // 4. Multi-store StaticUiHost honors /config.json default_store when hello omits it.
        let multiTransport = MockHTTPTransport { req in
            switch req.url.path {
            case "/.well-known/impromptu":
                return HTTPResponse(
                    statusCode: 200,
                    headers: ["Content-Type": "application/json"],
                    body: Data("""
                    {"service":"impromptu","role":"ui","protocol_version":1,"min_protocol_version":1,"ui_version":"1.0","asset_manifest_hash":"abcd1234","base_path":"","stores":[{"id":"alpha","url":"/stores/alpha","proxied":true},{"id":"team-b","url":"/stores/team-b","proxied":true}]}
                    """.utf8)
                )
            case "/config.json":
                return HTTPResponse(
                    statusCode: 200,
                    headers: ["Content-Type": "application/json"],
                    body: Data("{\"default_store\":\"team-b\"}".utf8)
                )
            case "/stores/team-b/.well-known/impromptu":
                return HTTPResponse(statusCode: 200, headers: ["Content-Type": "application/json"], body: storeHello)
            default:
                return HTTPResponse(statusCode: 404)
            }
        }
        let multiProbe = await ImpromptuAPIClient(transport: multiTransport).probeServer(rawBaseURL: "https://multi.tail1234.ts.net")
        guard case let .ok(_, multiHS) = multiProbe else {
            return XCTFail("Expected .ok multi-store probe, got \(multiProbe)")
        }
        XCTAssertEqual(multiHS.storeApiPrefix, "/stores/team-b/api/v1")
        XCTAssertEqual(multiHS.storeMountPrefix, "/stores/team-b")
    }

    func testOuterScrollPinningAndPassiveBootstrapInsets() throws {
        let paired = try NormalizedServerURL.parse("https://box.tail1234.ts.net", requireExplicitScheme: true)
        let script = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "__ch",
            eventToken: "tok",
            enableOfflineBootGuard: false
        )
        // Thin-PWA contract: ImpHost omits retired insets/haptics/caret/SharedWorker shims and
        // never injects CSS inset variables, host-layout attributes, scroll resets, or resize events.
        for forbidden in [
            "setAttribute('data-imp-host",
            "data-imp-host-kb",
            "data-imp-host-height",
            "--imp-inset-",
            "normalizeInsets",
            "insets: freeze(",
            "haptics: freeze(",
            "statusBar: freeze(",
            "captureEditableCaret",
            "window.SharedWorker",
            "background.v1",
            "applyInsetVars",
            "computeEffectiveKb",
            "makeEffectiveInsets",
            "resetOuterScroll",
            "dispatchInsetResize",
            "syncViewportInsets",
            "window.scrollTo(",
            "new Event('resize')",
            "window.visualViewport",
        ] {
            XCTAssertFalse(script.contains(forbidden), "Bootstrap script must stay thin-PWA (found \(forbidden))")
        }

        // Outer WKScrollView pinning resets drifted unzoomed offsets while preserving pinch-zoom.
        XCTAssertTrue(SafeInsets.isOuterScrollUnzoomed(isZooming: false, isZoomBouncing: false, zoomScale: 1.0))
        XCTAssertFalse(SafeInsets.isOuterScrollUnzoomed(isZooming: false, isZoomBouncing: false, zoomScale: 1.25))
        XCTAssertTrue(SafeInsets.shouldPinOuterScrollOffset(isZooming: false, isZoomBouncing: false, zoomScale: 1.0, offsetX: 0, offsetY: 240))
        XCTAssertTrue(SafeInsets.shouldPinOuterScrollOffset(isZooming: false, isZoomBouncing: false, zoomScale: 1.01, offsetX: 12, offsetY: 0))
        XCTAssertFalse(SafeInsets.shouldPinOuterScrollOffset(isZooming: false, isZoomBouncing: false, zoomScale: 1.0, offsetX: 0, offsetY: 0))
        XCTAssertFalse(SafeInsets.shouldPinOuterScrollOffset(isZooming: true, isZoomBouncing: false, zoomScale: 1.0, offsetX: 0, offsetY: 240))
        XCTAssertFalse(SafeInsets.shouldPinOuterScrollOffset(isZooming: false, isZoomBouncing: true, zoomScale: 1.0, offsetX: 0, offsetY: 240))
        XCTAssertFalse(SafeInsets.shouldPinOuterScrollOffset(isZooming: false, isZoomBouncing: false, zoomScale: 1.25, offsetX: 0, offsetY: 240))
        XCTAssertFalse(SafeInsets.shouldPinOuterScrollOffset(isZooming: false, isZoomBouncing: false, zoomScale: .nan, offsetX: 0, offsetY: 240))
    }

    func testWebDownloadPolicyAndFilenameSanitization() throws {
        let server = try NormalizedServerURL.parse("https://imp.example.ts.net/imp", requireExplicitScheme: true)
        let mainURL = try XCTUnwrap(URL(string: "https://imp.example.ts.net/imp/"))
        let zoneBMain = FrameContext(
            isMainFrame: true,
            securityOrigin: server.origin,
            frameURL: mainURL,
            webViewURL: mainURL
        )
        let zoneBSubframe = FrameContext(
            isMainFrame: false,
            securityOrigin: server.origin,
            frameURL: try XCTUnwrap(URL(string: "https://imp.example.ts.net/imp/widget_frame")),
            webViewURL: mainURL
        )
        let sameBlob = try XCTUnwrap(URL(string: "blob:https://imp.example.ts.net/550e8400-e29b-41d4-a716-446655440000"))
        let crossBlob = try XCTUnwrap(URL(string: "blob:https://evil.example/550e8400-e29b-41d4-a716-446655440000"))
        let nullBlob = try XCTUnwrap(URL(string: "blob:null/550e8400-e29b-41d4-a716-446655440000"))
        let credBlob = try XCTUnwrap(URL(string: "blob:https://user:pass@imp.example.ts.net/abc"))
        let dataURL = try XCTUnwrap(URL(string: "data:image/png;base64,iVBORw0KGgo="))
        let inScopeFile = try XCTUnwrap(URL(string: "https://imp.example.ts.net/imp/api/export.png"))
        let outOfBasePath = try XCTUnwrap(URL(string: "https://imp.example.ts.net/other/export.png"))

        XCTAssertTrue(WebDownloadPolicy.allowsZoneBDownload(url: sameBlob, sourceFrame: zoneBMain, pairedServer: server))
        XCTAssertTrue(WebDownloadPolicy.allowsZoneBDownload(url: inScopeFile, sourceFrame: zoneBMain, pairedServer: server))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneBDownload(url: sameBlob, sourceFrame: zoneBSubframe, pairedServer: server))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneBDownload(url: crossBlob, sourceFrame: zoneBMain, pairedServer: server))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneBDownload(url: nullBlob, sourceFrame: zoneBMain, pairedServer: server))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneBDownload(url: credBlob, sourceFrame: zoneBMain, pairedServer: server))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneBDownload(url: dataURL, sourceFrame: zoneBMain, pairedServer: server))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneBDownload(url: outOfBasePath, sourceFrame: zoneBMain, pairedServer: server))
        XCTAssertTrue(WebDownloadPolicy.allowsZoneBRedirect(to: inScopeFile, pairedServer: server))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneBRedirect(to: outOfBasePath, pairedServer: server))

        let zoneAURL = try XCTUnwrap(URL(string: "capacitor://localhost/index.html"))
        let zoneAMain = FrameContext(
            isMainFrame: true,
            securityOrigin: FrameGuard.zoneAOrigin,
            frameURL: zoneAURL,
            webViewURL: zoneAURL
        )
        let zoneABlob = try XCTUnwrap(URL(string: "blob:capacitor://localhost/12345678-1234-4234-8234-1234567890ab"))
        XCTAssertTrue(WebDownloadPolicy.allowsZoneADownload(url: zoneABlob, sourceFrame: zoneAMain))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneADownload(url: sameBlob, sourceFrame: zoneAMain))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneADownload(url: nullBlob, sourceFrame: zoneAMain))
        XCTAssertFalse(WebDownloadPolicy.allowsZoneARedirect(to: inScopeFile))

        XCTAssertTrue(WebDownloadPolicy.allowsExpectedContentLength(-1))
        XCTAssertTrue(WebDownloadPolicy.allowsExpectedContentLength(WebDownloadPolicy.maxExpectedBytes))
        XCTAssertFalse(WebDownloadPolicy.allowsExpectedContentLength(WebDownloadPolicy.maxExpectedBytes + 1))

        XCTAssertEqual(WebDownloadPolicy.sanitizeFilename("../../etc/passwd"), "passwd")
        XCTAssertEqual(WebDownloadPolicy.sanitizeFilename("..\\..\\feedback.png"), "feedback.png")
        XCTAssertEqual(WebDownloadPolicy.sanitizeFilename(".."), WebDownloadPolicy.fallbackFilename)
        XCTAssertEqual(WebDownloadPolicy.sanitizeFilename(".hidden"), "hidden")
        XCTAssertEqual(WebDownloadPolicy.sanitizeFilename(". .foo"), "foo")
        XCTAssertEqual(WebDownloadPolicy.sanitizeFilename("a:b\u{0000}c\n.png"), "a_bc.png")
        XCTAssertEqual(WebDownloadPolicy.sanitizeFilename("trailing/"), WebDownloadPolicy.fallbackFilename)
        let longName = String(repeating: "x", count: 300) + ".png"
        let sanitizedLong = WebDownloadPolicy.sanitizeFilename(longName)
        XCTAssertLessThanOrEqual(sanitizedLong.utf8.count, WebDownloadPolicy.maxFilenameUTF8Bytes)
        XCTAssertTrue(sanitizedLong.hasSuffix(".png"))
    }

    func testExternalLinkActivationCloudPairingAndPrunedBridge() throws {
        // ExternalLinkActivationPolicy: gesture (touch or pressesBegan) or VoiceOver link/new-window.
        XCTAssertTrue(ExternalLinkActivationPolicy.isAllowed(consumedGesture: true, isVoiceOverRunning: false, isLinkActivated: false, isNewWindow: true))
        XCTAssertFalse(ExternalLinkActivationPolicy.isAllowed(consumedGesture: false, isVoiceOverRunning: false, isLinkActivated: true, isNewWindow: true))
        XCTAssertTrue(ExternalLinkActivationPolicy.isAllowed(consumedGesture: false, isVoiceOverRunning: true, isLinkActivated: true, isNewWindow: false))
        XCTAssertTrue(ExternalLinkActivationPolicy.isAllowed(consumedGesture: false, isVoiceOverRunning: true, isLinkActivated: false, isNewWindow: true))
        XCTAssertFalse(ExternalLinkActivationPolicy.isAllowed(consumedGesture: false, isVoiceOverRunning: true, isLinkActivated: false, isNewWindow: false))

        // Cloud Mode B `https://<host>[<base_path>]/?pair=<token>` parsing + SFSVC burn guard.
        let token = "AbCdEfGhIjKlMnOpQrStUv"
        let rootPair = "https://cloud.example.com/?pair=\(token)"
        guard case let .pair(rawURI, serverURL, code, instanceId) = try ImpromptuURI.parse(rootPair) else {
            return XCTFail("Expected Cloud Mode B pair URI")
        }
        XCTAssertEqual(rawURI, rootPair)
        XCTAssertEqual(serverURL.baseURLString, "https://cloud.example.com")
        XCTAssertEqual(code, token)
        XCTAssertNil(instanceId)

        guard case let .pair(_, subServer, subCode, _) = try ImpromptuURI.parse("https://cloud.example.com/imp/?pair=\(token)") else {
            return XCTFail("Expected base-path Cloud Mode B pair URI")
        }
        XCTAssertEqual(subServer.baseURLString, "https://cloud.example.com/imp")
        XCTAssertEqual(subCode, token)

        for bad in [
            "http://cloud.example.com/?pair=\(token)",
            "http://127.0.0.1:8080/?pair=\(token)",
            "https://cloud.example.com/?pair=short",
            "https://cloud.example.com/?pair=\(token)&extra=1",
            "https://cloud.example.com/?pair=\(token)#frag",
            "https://cloud.example.com/pair?pair=\(token)",
            "https://cloud.example.com/pair?code=\(token)",
            "https://cloud.example.com/imp//?pair=\(token)",
            "https://user:pass@cloud.example.com/?pair=\(token)",
        ] {
            XCTAssertThrowsError(try ImpromptuURI.parse(bad), "Expected reject for \(bad)")
        }

        XCTAssertEqual(
            ImpromptuURI.classifyExternalURL(try XCTUnwrap(URL(string: rootPair))),
            .routeToZoneAPairing(rawURI: rootPair)
        )
        let extraPairURL = try XCTUnwrap(URL(string: "https://cloud.example.com/?pair=\(token)&next=1"))
        XCTAssertEqual(ImpromptuURI.classifyExternalURL(extraPairURL), .openInSystemBrowser(extraPairURL))
        let fragPairURL = try XCTUnwrap(URL(string: "https://cloud.example.com/#pair=\(token)"))
        XCTAssertEqual(ImpromptuURI.classifyExternalURL(fragPairURL), .openInSystemBrowser(fragPairURL))
        let unrelatedURL = try XCTUnwrap(URL(string: "https://example.com/docs?pair=2"))
        XCTAssertEqual(ImpromptuURI.classifyExternalURL(unrelatedURL), .openInSafariViewController(unrelatedURL))
        XCTAssertNil(ImpromptuURI.classifyExternalURL(try XCTUnwrap(URL(string: "javascript:alert(1)"))))

        // Pruned dead share.out bridge op and aligned forbidden Tier-1 cookie keys.
        XCTAssertFalse(ImpromptuConstants.impHostCapabilities.contains("share.out_v1"))
        XCTAssertFalse(ImpromptuConstants.impHostDemoCapabilities.contains("share.out_v1"))
        let shareEnv = try BridgeEnvelope.parse(body: ["v": 1, "id": "1", "op": "share.out", "args": ["text": "hi"]])
        XCTAssertThrowsError(try ImpHostRequest.decode(shareEnv))
        for key in ["imp_ui_session", "imp_ui_device", "__Host-imp_ui_session", "__Host-imp_ui_device"] {
            XCTAssertTrue(ImpromptuConstants.forbiddenTier1Keys.contains(key), "Missing forbidden key \(key)")
        }
    }
}
