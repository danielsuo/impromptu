import CryptoKit
import Foundation
@testable import Impromptu
import ImpromptuIOSCore
import Network
import UIKit
import WebKit
import XCTest

/// Loopback-only HTTP/1.1 static server serving signed `ui-bundle` OTA fixtures
/// on `http://127.0.0.1:<port>` and counting manifest vs asset fetches.
private final class ZoneAOTALoopbackServer: @unchecked Sendable {
    private let queue = DispatchQueue(label: "imp.test.zone-a-ota.http", attributes: .concurrent)
    private let lock = NSLock()
    private var listener: NWListener?
    private var manifestData = Data()
    private var manifestETag: String?
    private var files: [String: Data] = [:]
    private var manifestRequests = 0
    private var assetRequests = 0

    func setBundle(manifest: Data, files: [String: Data], etag: String? = nil) {
        lock.lock()
        self.manifestData = manifest
        self.files = files
        self.manifestETag = etag
        lock.unlock()
    }

    func resetCounts() {
        lock.lock()
        manifestRequests = 0
        assetRequests = 0
        lock.unlock()
    }

    var counts: (manifests: Int, assets: Int) {
        lock.lock()
        defer { lock.unlock() }
        return (manifestRequests, assetRequests)
    }

    func start() async throws -> UInt16 {
        let params = NWParameters.tcp
        params.allowLocalEndpointReuse = true
        params.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
        let lst = try NWListener(using: params)
        lock.withLock { listener = lst }
        lst.newConnectionHandler = { [weak self] conn in
            self?.handle(conn)
        }
        final class OnceFlag: @unchecked Sendable {
            private let lock = NSLock()
            private var done = false
            func claim() -> Bool {
                lock.lock()
                defer { lock.unlock() }
                if done { return false }
                done = true
                return true
            }
        }
        return try await withCheckedThrowingContinuation { cont in
            let once = OnceFlag()
            let finish: @Sendable (Result<UInt16, Error>) -> Void = { res in
                if once.claim() { cont.resume(with: res) }
            }
            lst.stateUpdateHandler = { state in
                switch state {
                case .ready:
                    if let port = lst.port?.rawValue {
                        finish(.success(port))
                    } else {
                        finish(.failure(NSError(domain: "ZoneAOTALoopbackServer", code: 1)))
                    }
                case let .failed(err):
                    finish(.failure(err))
                case .cancelled:
                    finish(.failure(CancellationError()))
                default:
                    break
                }
            }
            lst.start(queue: queue)
        }
    }

    func stop() {
        lock.lock()
        let lst = listener
        listener = nil
        lock.unlock()
        lst?.cancel()
    }

    private func handle(_ conn: NWConnection) {
        conn.start(queue: queue)
        receiveHeader(conn, buffer: Data())
    }

    private func receiveHeader(_ conn: NWConnection, buffer: Data) {
        conn.receive(minimumIncompleteLength: 1, maximumLength: 16_384) { [weak self] chunk, _, isComplete, err in
            guard let self, err == nil else {
                conn.cancel()
                return
            }
            var next = buffer
            if let chunk { next.append(chunk) }
            if let range = next.range(of: Data("\r\n\r\n".utf8)) {
                let text = String(decoding: next[..<range.lowerBound], as: UTF8.self)
                self.respond(to: text, on: conn)
                return
            }
            if isComplete || next.count > 65_536 {
                conn.cancel()
                return
            }
            self.receiveHeader(conn, buffer: next)
        }
    }

    private func respond(to header: String, on conn: NWConnection) {
        let lines = header.components(separatedBy: "\r\n")
        let parts = (lines.first ?? "").split(separator: " ")
        guard parts.count >= 2 else {
            send(400, "Bad Request", "text/plain", Data(), false, nil, conn)
            return
        }
        let method = String(parts[0]).uppercased()
        let rawPath = String(parts[1]).split(separator: "?", maxSplits: 1).first.map(String.init) ?? "/"
        let path = rawPath.removingPercentEncoding ?? rawPath
        let headOnly = method == "HEAD"
        let prefix = "/ui-bundle/"
        guard path.hasPrefix(prefix) else {
            send(404, "Not Found", "text/plain", Data(), headOnly, nil, conn)
            return
        }
        let rel = String(path.dropFirst(prefix.count))
        if rel == ImpromptuConstants.uiBundleManifestFile {
            let ifNoneMatch = lines.dropFirst().compactMap { line -> String? in
                guard let colon = line.firstIndex(of: ":") else { return nil }
                let name = line[..<colon].trimmingCharacters(in: .whitespaces).lowercased()
                guard name == "if-none-match" else { return nil }
                return line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            }.first
            lock.lock()
            manifestRequests += 1
            let body = manifestData
            let etag = manifestETag
            lock.unlock()
            if let etag, ifNoneMatch == etag {
                send(304, "Not Modified", "application/json; charset=utf-8", Data(), true, etag, conn)
            } else {
                send(200, "OK", "application/json; charset=utf-8", body, headOnly, etag, conn)
            }
            return
        }
        lock.lock()
        assetRequests += 1
        let payload = files[rel]
        lock.unlock()
        guard let payload else {
            send(404, "Not Found", "text/plain", Data(), headOnly, nil, conn)
            return
        }
        let ext = (rel as NSString).pathExtension
        send(200, "OK", ZoneAAssetResolver.mimeType(forExtension: ext), payload, headOnly, nil, conn)
    }

    private func send(
        _ status: Int,
        _ reason: String,
        _ mime: String,
        _ body: Data,
        _ headOnly: Bool,
        _ etag: String?,
        _ conn: NWConnection
    ) {
        var headers = [
            "HTTP/1.1 \(status) \(reason)",
            "Content-Type: \(mime)",
            "Content-Length: \(body.count)",
            "Cache-Control: no-store",
            "Connection: close",
        ]
        if let etag {
            headers.append("ETag: \(etag)")
        }
        headers.append("")
        headers.append("")
        var payload = Data(headers.joined(separator: "\r\n").utf8)
        if !headOnly {
            payload.append(body)
        }
        conn.send(content: payload, completion: .contentProcessed { _ in conn.cancel() })
    }
}

/// Real iOS Simulator end-to-end tests for signed Zone A OTA updates via
/// `UIBundleManager`, `ZoneASchemeHandler`, `UIBundleBootWatchdog`, and
/// `RootViewController` backed by an ephemeral Ed25519 keypair and loopback server.
@MainActor
final class ZoneAOTATests: XCTestCase {
    private static var retainedWindows: [UIWindow] = []

    private static func sha256Hex(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private static func hex(_ data: Data) -> String {
        data.map { String(format: "%02x", $0) }.joined()
    }

    private func bundledPaths() throws -> (uiBundle: URL, www: URL, manifest: UIBundleManifest) {
        let resources = try XCTUnwrap(Bundle.main.resourceURL, "Missing Bundle.main.resourceURL")
        let uiBundle = resources.appendingPathComponent(ImpromptuConstants.bundledUIBundleDirectory, isDirectory: true)
        let www = resources.appendingPathComponent(ImpromptuConstants.bundledZoneADirectory, isDirectory: true)
        let manifestData = try Data(contentsOf: uiBundle.appendingPathComponent(ImpromptuConstants.uiBundleManifestFile))
        let manifest = try JSONDecoder().decode(UIBundleManifest.self, from: manifestData)
        return (uiBundle, www, manifest)
    }

    /// Loads the trimmed Zone A-only OTA file set (`ui/dist/asset_manifest.json`,
    /// `ui/dist/theme.css`, and `www/**`) from `Bundle.main`.
    private func loadZoneAOnlyFiles(uiBundle: URL, www: URL) throws -> [String: Data] {
        var files: [String: Data] = [:]
        for anchor in ["ui/dist/asset_manifest.json", "ui/dist/theme.css"] {
            files[anchor] = try Data(contentsOf: uiBundle.appendingPathComponent(anchor))
        }
        let fm = FileManager.default
        let canonWWW = www.resolvingSymlinksInPath()
        let prefix = canonWWW.path.hasSuffix("/") ? canonWWW.path : canonWWW.path + "/"
        let enumerator = try XCTUnwrap(fm.enumerator(at: canonWWW, includingPropertiesForKeys: [.isRegularFileKey]))
        for case let fileURL as URL in enumerator {
            let values = try fileURL.resourceValues(forKeys: [.isRegularFileKey])
            guard values.isRegularFile == true else { continue }
            let resolved = fileURL.resolvingSymlinksInPath().path
            guard resolved.hasPrefix(prefix) else { continue }
            let rel = "www/" + String(resolved.dropFirst(prefix.count))
            files[rel] = try Data(contentsOf: fileURL)
        }
        return files
    }

    private func makeSignedManifest(
        uiVersion: String,
        minAppVersion: String,
        assetManifestHash: String,
        files: [String: Data],
        signingKey: Curve25519.Signing.PrivateKey?,
        extraFileEntries: [String: [String: Any]] = [:]
    ) throws -> Data {
        var fileMap: [String: [String: Any]] = [:]
        for (rel, data) in files {
            fileMap[rel] = [
                "bytes": data.count,
                "sha256": Self.sha256Hex(data),
            ]
        }
        for (rel, entry) in extraFileEntries {
            fileMap[rel] = entry
        }
        var raw: [String: Any] = [
            "asset_manifest_hash": assetManifestHash,
            "files": fileMap,
            "min_app_version": minAppVersion,
            "plugins": [String: Any](),
            "schema_version": 1,
            "ui_version": uiVersion,
        ]
        if let signingKey {
            let unsignedBytes = try JSONSerialization.data(
                withJSONObject: raw,
                options: [.sortedKeys, .withoutEscapingSlashes]
            )
            let parsed = try JSONDecoder().decode(UIBundleManifest.self, from: unsignedBytes)
            let sig = try signingKey.signature(for: parsed.canonicalSigningPayload())
            raw["signature"] = Self.hex(sig)
        }
        return try JSONSerialization.data(
            withJSONObject: raw,
            options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        )
    }

    private func activeWindowScene() async throws -> UIWindowScene {
        let deadline = Date().addingTimeInterval(15)
        var fallback: UIWindowScene?
        while Date() < deadline {
            let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            if let active = scenes.first(where: { $0.activationState == .foregroundActive }) {
                return active
            }
            fallback = scenes.first
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        return try XCTUnwrap(fallback, "No connected UIWindowScene in Impromptu test host")
    }

    private func outputDirectory() -> URL? {
        guard let raw = ProcessInfo.processInfo.environment["TEST_UNDECLARED_OUTPUTS_DIR"]?
            .trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else {
            return nil
        }
        let dir = URL(fileURLWithPath: raw, isDirectory: true)
            .appendingPathComponent("ios-zone-a-ota", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func capturePNG(_ webView: WKWebView, name: String) async throws {
        let bounds = webView.bounds
        let width = max(1, bounds.width > 0 ? bounds.width : 402)
        let height = max(1, bounds.height > 0 ? bounds.height : 874)
        let cfg = WKSnapshotConfiguration()
        cfg.rect = CGRect(x: 0, y: 0, width: width, height: height)
        cfg.snapshotWidth = NSNumber(value: Double(width))
        cfg.afterScreenUpdates = true
        let image = try await webView.takeSnapshot(configuration: cfg)
        let data = try XCTUnwrap(image.pngData(), "PNG encode failed for \(name)")
        if let dir = outputDirectory() {
            try data.write(to: dir.appendingPathComponent(name), options: .atomic)
        }
        let att = XCTAttachment(data: data, uniformTypeIdentifier: "public.png")
        att.name = name
        att.lifetime = .keepAlways
        add(att)
    }

    private func waitForJS(_ webView: WKWebView, _ expr: String, timeout: TimeInterval = 25) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let ok = try? await webView.evaluateJavaScript(expr) as? Bool, ok {
                return true
            }
            try? await Task.sleep(nanoseconds: 80_000_000)
        }
        return false
    }

    private func openSettingsAndScrollToBundle(_ webView: WKWebView) async throws {
        let ready = await waitForJS(
            webView,
            "document.getElementById('imp-root')?.dataset.zoneAReady === '1' && Boolean(document.querySelector('[data-testid=\"open-settings\"]'))"
        )
        XCTAssertTrue(ready, "Zone A did not finish booting with open-settings button")
        _ = try await webView.evaluateJavaScript("""
        (() => {
          const el = document.querySelector('[data-testid="open-settings"]');
          (el?.querySelector('button') ?? el)?.click();
          return true;
        })()
        """)
        let opened = await waitForJS(
            webView,
            "Boolean(document.querySelector('[data-testid=\"settings-ui-bundle-source\"]'))",
            timeout: 10
        )
        XCTAssertTrue(opened, "Zone A Settings Live UI updates section did not render")
        _ = try await webView.evaluateJavaScript("""
        (() => {
          const el = document.querySelector('[data-testid="settings-ui-bundle-source"]');
          el?.scrollIntoView({ block: 'center', behavior: 'instant' });
          return true;
        })()
        """)
        try await Task.sleep(nanoseconds: 150_000_000)
    }

    private func clickTestId(_ webView: WKWebView, _ testId: String) async throws {
        _ = try await webView.evaluateJavaScript("""
        (() => {
          const el = document.querySelector('[data-testid="\(testId)"]');
          (el?.querySelector('button') ?? el)?.click();
          return true;
        })()
        """)
    }

    private func mountRoot(
        manager: UIBundleManager,
        channelConfig: UIBundleChannelConfig
    ) async throws -> (UIWindow, RootViewController) {
        let scene = try await activeWindowScene()
        let root = RootViewController(
            configuration: AppConfiguration.current(),
            uiBundleManager: manager,
            uiBundleChannelConfig: channelConfig
        )
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        window.rootViewController = root
        window.makeKeyAndVisible()
        Self.retainedWindows.append(window)
        return (window, root)
    }

    private func waitForBootConfirmed(stateURL: URL, timeout: TimeInterval = 6) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let data = try? Data(contentsOf: stateURL),
               let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               obj["zone_a_boot_confirmed"] as? Bool == true {
                return true
            }
            try? await Task.sleep(nanoseconds: 80_000_000)
        }
        return false
    }

    /// 1. Valid signed trimmed Zone A OTA bundle stages silently without mid-session
    ///    reload (opt-in), activates on tapping `Update UI`, renders updated Zone A UI,
    ///    persists across restart, rejects bridge `manifestUrl` overrides, and resets
    ///    cleanly to immutable `Bundle.main/www` via `Reset cached UI`.
    func testValidSignedZoneAOTAOptInApplyPersistAndResetToBundled() async throws {
        let (uiBundle, www, bundledManifest) = try bundledPaths()
        let appVersion = bundledManifest.minAppVersion

        // Verify dead plugin-assets/* is stripped from Bundle.main/www and the in-app
        // ui_version matches the Zone A-only OTA subset digest.
        XCTAssertFalse(
            FileManager.default.fileExists(atPath: www.appendingPathComponent("plugin-assets").path),
            "Bundle.main/www must not contain unused plugin-assets/*"
        )
        let baseFiles = try loadZoneAOnlyFiles(uiBundle: uiBundle, www: www)
        XCTAssertFalse(baseFiles.keys.contains { $0.hasPrefix("www/plugin-assets/") })
        XCTAssertFalse(baseFiles.keys.contains { $0.hasPrefix("plugins/") })
        XCTAssertEqual(
            baseFiles.keys.filter { !$0.hasPrefix("www/") }.sorted(),
            ["ui/dist/asset_manifest.json", "ui/dist/theme.css"]
        )
        var digestInput = "asset_manifest_hash=\(bundledManifest.assetManifestHash)\n"
        for rel in baseFiles.keys.sorted() {
            let data = baseFiles[rel]!
            digestInput += "\(rel)\0\(data.count)\0\(Self.sha256Hex(data))\n"
        }
        let expectedVersion = String(Self.sha256Hex(Data(digestInput.utf8)).prefix(16))
        XCTAssertEqual(
            bundledManifest.uiVersion,
            expectedVersion,
            "Bundled ui_version must match Zone A-only OTA digest to avoid spurious update prompts"
        )

        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = Self.hex(signingKey.publicKey.rawRepresentation)
        let v1Manifest = try makeSignedManifest(
            uiVersion: bundledManifest.uiVersion,
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: baseFiles,
            signingKey: signingKey
        )

        // Build a visibly updated v2-ota Zone A bundle without altering inline CSP script hashes.
        var v2Files = baseFiles
        let rawIndex = try XCTUnwrap(String(data: try XCTUnwrap(v2Files["www/index.html"]), encoding: .utf8))
        let patchedIndex = rawIndex.replacingOccurrences(of: "<html ", with: "<html data-zone-a-ota=\"v2-ota\" ")
        XCTAssertNotEqual(patchedIndex, rawIndex)
        v2Files["www/index.html"] = Data(patchedIndex.utf8)
        let rawAppJS = try XCTUnwrap(String(data: try XCTUnwrap(v2Files["www/zone-a/app.js"]), encoding: .utf8))
        let patchedAppJS = rawAppJS.replacingOccurrences(of: "'Live UI updates'", with: "'Live UI updates (OTA v2)'")
        XCTAssertNotEqual(patchedAppJS, rawAppJS)
        v2Files["www/zone-a/app.js"] = Data(patchedAppJS.utf8)
        let v2Manifest = try makeSignedManifest(
            uiVersion: "v2-ota",
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: v2Files,
            signingKey: signingKey
        )

        let server = ZoneAOTALoopbackServer()
        server.setBundle(manifest: v1Manifest, files: baseFiles, etag: "\"v1\"")
        let port = try await server.start()
        defer { server.stop() }
        let feedURL = "http://127.0.0.1:\(port)/ui-bundle/ui-bundle-manifest.json"

        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-sim-ota-\(UUID().uuidString)")
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let manager = UIBundleManager(
            appSupportURL: support,
            bundledURL: uiBundle,
            bundledZoneAURL: www,
            appVersion: appVersion,
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL
        )
        let channel = UIBundleChannelConfig(
            defaultManifestURL: feedURL,
            requiredPublicKeyHex: pubHex,
            autoCheckEnabled: true
        )
        let (window, root) = try await mountRoot(manager: manager, channelConfig: channel)
        defer { window.isHidden = true }
        let webView = try XCTUnwrap(root.zoneAWebView)

        try await openSettingsAndScrollToBundle(webView)
        let initialSource = try await webView.evaluateJavaScript(
            "document.querySelector('[data-testid=\"settings-ui-bundle-source\"]')?.textContent?.trim() ?? ''"
        ) as? String
        XCTAssertEqual(initialSource, "Bundled")

        // Live impZoneA bridge must reject arbitrary paired-host manifestUrl overrides.
        let bridgeRejected = try await webView.callAsyncJavaScript(
            """
            try {
              await window.webkit.messageHandlers.impZoneA.postMessage({
                v: 1,
                id: 'ota-override-check',
                op: 'uiBundle.check',
                args: { manifestUrl: 'https://paired.example.com/ui-bundle/ui-bundle-manifest.json' }
              });
              return false;
            } catch (err) {
              return String(err).includes('manifestUrl');
            }
            """,
            arguments: [:],
            in: nil,
            contentWorld: .page
        ) as? Bool
        XCTAssertEqual(bridgeRejected, true, "impZoneA bridge must reject manifestUrl overrides")

        // Publish v2-ota and trigger check: must stage silently without reloading mid-session.
        _ = try await webView.evaluateJavaScript("window.__otaSessionSentinel = 'alive'; true")
        server.setBundle(manifest: v2Manifest, files: v2Files, etag: "\"v2\"")
        try await clickTestId(webView, "settings-ui-bundle-check")

        let stagedVisible = await waitForJS(
            webView,
            "Boolean(document.querySelector('[data-testid=\"settings-ui-bundle-apply\"]')) && (document.querySelector('[data-testid=\"settings-ui-bundle-pending\"]')?.textContent?.includes('v2-ota') ?? false)",
            timeout: 25
        )
        XCTAssertTrue(stagedVisible, "Staged v2-ota did not surface Update UI button in Settings")
        let sentinel = try await webView.evaluateJavaScript("window.__otaSessionSentinel ?? ''") as? String
        XCTAssertEqual(sentinel, "alive", "Staging an OTA update must not reload Zone A mid-session")
        let stagedStatus = await manager.status()
        XCTAssertEqual(stagedStatus.activeSource, .bundled)
        XCTAssertEqual(stagedStatus.pendingUpdateVersion, "v2-ota")
        _ = try await webView.evaluateJavaScript(
            "document.querySelector('[data-testid=\"settings-ui-bundle-source\"]')?.scrollIntoView({ block: 'center', behavior: 'instant' }); true"
        )
        try await Task.sleep(nanoseconds: 150_000_000)
        try await capturePNG(webView, name: "zone-a-ota-settings-staged.png")

        // Explicit opt-in: tap Update UI -> activates v2-ota and reloads updated Zone A.
        try await clickTestId(webView, "settings-ui-bundle-apply")
        let v2Loaded = await waitForJS(
            webView,
            "document.documentElement.dataset.zoneAOta === 'v2-ota' && document.getElementById('imp-root')?.dataset.zoneAReady === '1'",
            timeout: 20
        )
        XCTAssertTrue(v2Loaded, "Zone A did not reload into signed v2-ota bundle")
        let stateURL = support.appendingPathComponent("ui-bundles/state.json")
        let confirmed = await waitForBootConfirmed(stateURL: stateURL)
        XCTAssertTrue(confirmed, "Watchdog did not confirm v2-ota Zone A boot")

        try await openSettingsAndScrollToBundle(webView)
        let activeInfoRaw = try await webView.evaluateJavaScript("""
        JSON.stringify({
          source: document.querySelector('[data-testid="settings-ui-bundle-source"]')?.textContent?.trim() ?? '',
          version: document.querySelector('[data-testid="settings-ui-bundle-version"]')?.textContent?.trim() ?? '',
          resetDisabled: Boolean(document.querySelector('[data-testid="settings-ui-bundle-reset"]')?.disabled),
          hasUpdatedHeading: document.body.textContent?.includes('Live UI updates (OTA v2)') ?? false
        })
        """) as? String
        let activeInfo = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(try XCTUnwrap(activeInfoRaw).utf8)) as? [String: Any]
        )
        XCTAssertEqual(activeInfo["source"] as? String, "Live update")
        XCTAssertTrue((activeInfo["version"] as? String)?.contains("v2-ota") == true)
        XCTAssertEqual(activeInfo["resetDisabled"] as? Bool, false)
        XCTAssertEqual(activeInfo["hasUpdatedHeading"] as? Bool, true)
        try await capturePNG(webView, name: "zone-a-ota-settings-active.png")

        // Once applied and confirmed, a fresh UIBundleManager boots the persisted v2-ota bundle.
        let supportCopy = tmp.appendingPathComponent("support-copy", isDirectory: true)
        try FileManager.default.copyItem(at: support, to: supportCopy)
        let restarted = UIBundleManager(
            appSupportURL: supportCopy,
            bundledURL: uiBundle,
            bundledZoneAURL: www,
            appVersion: appVersion,
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL
        )
        let persistedRoot = await restarted.resolveZoneARoot(bundledFallback: www)
        XCTAssertEqual(persistedRoot.source, .hotReload)
        XCTAssertEqual(persistedRoot.version, "v2-ota")

        // Tap Reset cached UI -> clears active OTA and reloads immutable Bundle.main/www.
        try await clickTestId(webView, "settings-ui-bundle-reset")
        let resetLoaded = await waitForJS(
            webView,
            "!document.documentElement.dataset.zoneAOta && document.getElementById('imp-root')?.dataset.zoneAReady === '1'",
            timeout: 20
        )
        XCTAssertTrue(resetLoaded, "Reset cached UI did not reload immutable Bundle.main/www")
        let resetStatus = await manager.status()
        XCTAssertEqual(resetStatus.activeSource, .bundled)
        XCTAssertEqual(resetStatus.activeVersion, bundledManifest.uiVersion)

        try await openSettingsAndScrollToBundle(webView)
        let resetInfoRaw = try await webView.evaluateJavaScript("""
        JSON.stringify({
          source: document.querySelector('[data-testid="settings-ui-bundle-source"]')?.textContent?.trim() ?? '',
          resetDisabled: Boolean(document.querySelector('[data-testid="settings-ui-bundle-reset"]')?.disabled),
          hasUpdatedHeading: document.body.textContent?.includes('Live UI updates (OTA v2)') ?? false
        })
        """) as? String
        let resetInfo = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(try XCTUnwrap(resetInfoRaw).utf8)) as? [String: Any]
        )
        XCTAssertEqual(resetInfo["source"] as? String, "Bundled")
        XCTAssertEqual(resetInfo["resetDisabled"] as? Bool, true)
        XCTAssertEqual(resetInfo["hasUpdatedHeading"] as? Bool, false)
        try await capturePNG(webView, name: "zone-a-ota-settings-reset.png")
    }

    /// 2. Tampered bytes, wrong/missing Ed25519 signature, unpinned key, cross-origin
    ///    override, incompatible `min_app_version`, path traversal, oversized entry,
    ///    and symlinked staged asset all fail closed without replacing `Bundle.main/www`.
    func testFailClosedRejectionsPreserveBundledZoneA() async throws {
        XCTAssertLessThanOrEqual(ImpromptuConstants.uiBundleBootTimeoutSeconds, 4.0)
        let (uiBundle, www, bundledManifest) = try bundledPaths()
        let appVersion = bundledManifest.minAppVersion
        let signingKey = Curve25519.Signing.PrivateKey()
        let wrongKey = Curve25519.Signing.PrivateKey()
        let pubHex = Self.hex(signingKey.publicKey.rawRepresentation)

        let compactFiles: [String: Data] = [
            "ui/dist/asset_manifest.json": try Data(contentsOf: uiBundle.appendingPathComponent("ui/dist/asset_manifest.json")),
            "ui/dist/theme.css": try Data(contentsOf: uiBundle.appendingPathComponent("ui/dist/theme.css")),
            "www/index.html": Data("<!doctype html><div id=\"imp-root\"></div>".utf8),
            "www/zone-a/app.js": Data("export const ok = true;\n".utf8),
        ]

        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-sim-ota-neg-\(UUID().uuidString)")
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let server = ZoneAOTALoopbackServer()
        let port = try await server.start()
        defer { server.stop() }
        let feedURL = "http://127.0.0.1:\(port)/ui-bundle/ui-bundle-manifest.json"

        let manager = UIBundleManager(
            appSupportURL: support,
            bundledURL: nil,
            bundledZoneAURL: www,
            appVersion: appVersion,
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL
        )

        // (a) Unpinned manager rejects before touching the network.
        let unpinned = UIBundleManager(
            appSupportURL: tmp.appendingPathComponent("support-unpinned", isDirectory: true),
            bundledURL: nil,
            bundledZoneAURL: www,
            appVersion: appVersion,
            requiredPublicKeyHex: nil,
            defaultManifestURL: feedURL
        )
        let unsignedManifest = try makeSignedManifest(
            uiVersion: "v-unsigned",
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: compactFiles,
            signingKey: nil
        )
        server.setBundle(manifest: unsignedManifest, files: compactFiles)
        server.resetCounts()
        let unpinnedRes = await unpinned.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(unpinnedRes.outcome, .rejected)
        XCTAssertEqual(server.counts.manifests, 0)
        XCTAssertEqual(server.counts.assets, 0)

        // (b) Cross-origin override rejects before touching the network.
        let crossRes = await manager.checkAndApply(
            manifestURL: "https://paired.example.com/ui-bundle/ui-bundle-manifest.json",
            armBootWatchdog: false,
            activateImmediately: false
        )
        XCTAssertEqual(crossRes.outcome, .rejected)
        XCTAssertEqual(server.counts.manifests, 0)

        // (c) Missing signature.
        let missingSigRes = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(missingSigRes.outcome, .rejected)
        XCTAssertEqual(server.counts.assets, 0)

        // (d) Wrong Ed25519 signing key.
        let wrongSigManifest = try makeSignedManifest(
            uiVersion: "v-wrong-sig",
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: compactFiles,
            signingKey: wrongKey
        )
        server.setBundle(manifest: wrongSigManifest, files: compactFiles)
        server.resetCounts()
        let wrongSigRes = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(wrongSigRes.outcome, .rejected)
        XCTAssertEqual(server.counts.assets, 0)

        // (e) Incompatible min_app_version > current.
        let futureManifest = try makeSignedManifest(
            uiVersion: "v-future",
            minAppVersion: "999.0.0",
            assetManifestHash: bundledManifest.assetManifestHash,
            files: compactFiles,
            signingKey: signingKey
        )
        server.setBundle(manifest: futureManifest, files: compactFiles)
        server.resetCounts()
        let futureRes = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(futureRes.outcome, .rejected)
        XCTAssertEqual(server.counts.assets, 0)

        // (f) Path traversal & absolute path entries.
        let dummySHA = Self.sha256Hex(Data("x".utf8))
        for badPath in ["www/../evil.js", "/etc/passwd.txt"] {
            let badManifest = try makeSignedManifest(
                uiVersion: "v-traversal",
                minAppVersion: appVersion,
                assetManifestHash: bundledManifest.assetManifestHash,
                files: compactFiles,
                signingKey: signingKey,
                extraFileEntries: [badPath: ["bytes": 1, "sha256": dummySHA]]
            )
            server.setBundle(manifest: badManifest, files: compactFiles)
            server.resetCounts()
            let res = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
            XCTAssertEqual(res.outcome, .rejected, "Expected rejection for \(badPath)")
            XCTAssertEqual(server.counts.assets, 0)
        }

        // (g) Oversized file entry (> maxUIBundleFileBytes).
        let hugeManifest = try makeSignedManifest(
            uiVersion: "v-huge",
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: compactFiles,
            signingKey: signingKey,
            extraFileEntries: [
                "www/zone-a/huge.js": [
                    "bytes": ImpromptuConstants.maxUIBundleFileBytes + 1,
                    "sha256": dummySHA,
                ],
            ]
        )
        server.setBundle(manifest: hugeManifest, files: compactFiles)
        server.resetCounts()
        let hugeRes = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(hugeRes.outcome, .rejected)
        XCTAssertEqual(server.counts.assets, 0)

        // (h) Tampered asset bytes (SHA-256 mismatch).
        let validManifest = try makeSignedManifest(
            uiVersion: "v-tampered",
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: compactFiles,
            signingKey: signingKey
        )
        var tamperedFiles = compactFiles
        tamperedFiles["www/zone-a/app.js"] = Data("export const ok = false;\n".utf8)
        server.setBundle(manifest: validManifest, files: tamperedFiles)
        let tamperRes = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(tamperRes.outcome, .rejected)

        // (i) Symlink injected into a staged release fails closed on activation.
        let symManifest = try makeSignedManifest(
            uiVersion: "v-symlink",
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: compactFiles,
            signingKey: signingKey
        )
        server.setBundle(manifest: symManifest, files: compactFiles)
        let stagedRes = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(stagedRes.outcome, .updated)
        let outsideTarget = tmp.appendingPathComponent("outside.js")
        try Data("export const ok = true;\n".utf8).write(to: outsideTarget)
        let stagedAppJS = support.appendingPathComponent("ui-bundles/releases/v-symlink/www/zone-a/app.js")
        try FileManager.default.removeItem(at: stagedAppJS)
        try FileManager.default.createSymbolicLink(at: stagedAppJS, withDestinationURL: outsideTarget)
        do {
            _ = try await manager.activateStagedUpdate(armBootWatchdog: false)
            XCTFail("Expected symlinked staged Zone A asset to fail activation")
        } catch {
            // Expected fail-closed rejection.
        }

        let resolved = await manager.resolveZoneARoot(bundledFallback: www)
        XCTAssertEqual(resolved.source, .bundled)
        XCTAssertEqual(resolved.rootURL, www.standardizedFileURL)
    }

    /// 3. A validly signed broken Zone A OTA bundle that never marks `data-zone-a-ready="1"`
    ///    triggers the <= 4s boot watchdog, auto-quarantines its version, reloads immutable
    ///    `Bundle.main/www`, and is not re-downloaded on the next check.
    func testBrokenSignedZoneAOTATimesOutQuarantinesAndFallsBackToBundled() async throws {
        let (uiBundle, www, bundledManifest) = try bundledPaths()
        let appVersion = bundledManifest.minAppVersion
        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = Self.hex(signingKey.publicKey.rawRepresentation)

        let brokenFiles: [String: Data] = [
            "ui/dist/asset_manifest.json": try Data(contentsOf: uiBundle.appendingPathComponent("ui/dist/asset_manifest.json")),
            "ui/dist/theme.css": try Data(contentsOf: uiBundle.appendingPathComponent("ui/dist/theme.css")),
            "www/index.html": Data(
                "<!doctype html><html data-zone-a-ota=\"v3-broken\"><body><div id=\"imp-root\"></div></body></html>\n".utf8
            ),
        ]
        let brokenManifest = try makeSignedManifest(
            uiVersion: "v3-broken",
            minAppVersion: appVersion,
            assetManifestHash: bundledManifest.assetManifestHash,
            files: brokenFiles,
            signingKey: signingKey
        )

        let server = ZoneAOTALoopbackServer()
        server.setBundle(manifest: brokenManifest, files: brokenFiles, etag: "\"v3-broken\"")
        let port = try await server.start()
        defer { server.stop() }
        let feedURL = "http://127.0.0.1:\(port)/ui-bundle/ui-bundle-manifest.json"

        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("imp-sim-ota-wd-\(UUID().uuidString)")
        let support = tmp.appendingPathComponent("support", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        let manager = UIBundleManager(
            appSupportURL: support,
            bundledURL: nil,
            bundledZoneAURL: www,
            appVersion: appVersion,
            requiredPublicKeyHex: pubHex,
            defaultManifestURL: feedURL
        )
        let channel = UIBundleChannelConfig(
            defaultManifestURL: feedURL,
            requiredPublicKeyHex: pubHex,
            autoCheckEnabled: false
        )
        let (window, root) = try await mountRoot(manager: manager, channelConfig: channel)
        defer { window.isHidden = true }
        let webView = try XCTUnwrap(root.zoneAWebView)

        try await openSettingsAndScrollToBundle(webView)
        try await clickTestId(webView, "settings-ui-bundle-check")
        let staged = await waitForJS(
            webView,
            "Boolean(document.querySelector('[data-testid=\"settings-ui-bundle-apply\"]'))",
            timeout: 15
        )
        XCTAssertTrue(staged, "Broken signed bundle did not stage for opt-in")

        try await clickTestId(webView, "settings-ui-bundle-apply")
        let brokenCommitted = await waitForJS(
            webView,
            "document.documentElement.dataset.zoneAOta === 'v3-broken'",
            timeout: 10
        )
        XCTAssertTrue(brokenCommitted, "Broken signed bundle did not commit before watchdog check")

        // Real 4s UIBundleBootWatchdog must roll back and reload immutable Bundle.main/www.
        let recovered = await waitForJS(
            webView,
            "!document.documentElement.dataset.zoneAOta && document.getElementById('imp-root')?.dataset.zoneAReady === '1'",
            timeout: 15
        )
        XCTAssertTrue(recovered, "Watchdog did not recover back to immutable Bundle.main/www")

        let afterStatus = await manager.status()
        XCTAssertEqual(afterStatus.activeSource, .bundled)
        XCTAssertTrue(
            afterStatus.lastError?.contains("4s boot handshake timeout") == true,
            "Expected 4s watchdog timeout reason, got \(String(describing: afterStatus.lastError))"
        )

        // Subsequent check must reject the quarantined version without re-downloading assets.
        server.resetCounts()
        let retry = await manager.checkAndApply(armBootWatchdog: false, activateImmediately: false)
        XCTAssertEqual(retry.outcome, .rejected)
        XCTAssertTrue(
            retry.reason?.contains("quarantined") == true,
            "Expected quarantined rejection, got \(String(describing: retry.reason))"
        )
        XCTAssertEqual(server.counts.assets, 0, "Quarantined OTA bundle must not be re-downloaded")
    }
}
