import CryptoKit
import Foundation
@testable import Impromptu
import ImpromptuIOSCore
import Network
import UIKit
import WebKit
import XCTest

private struct VisualMatrixManifest: Decodable {
    let schema_version: Int
    let seed_epoch_ms: Int64
    let timezone: String
    let locale: String
    let ios_modes: [String]
    let views: [VisualMatrixView]
}

private struct VisualMatrixView: Decodable {
    let id: String
    let page: String
    let plugin: String
    let mode: String
    let title: String
    let composer: Bool
    let web: Bool
    let ios: Bool
    let detail: Bool?
    let params: [String: String]?
    let expect_text: String?
}

private struct MatrixCellAudit: Decodable {
    let mounted: Bool
    let seedMatched: Bool
    let docOverflowPx: Int
    let viewOverflowPx: Int
    let viewRightBleedPx: Int
    let kbOpen: Bool
    let barBottom: Int?
    let navMode: String
    let innerWidth: Int
    let innerHeight: Int
    let route: String
    let settleMs: Int
    let timestamps: [String]
    let error: String?
}

private struct MatrixClockProbe: Decodable {
    let seedEpochMs: Int64
    let seedTimezone: String
    let seedLocale: String
    let nowBefore: Int64
    let nowAfter: Int64
    let ctor0: Int64
    let ctorMs: Int64
    let ctorParts: String
    let ctorUndefNaN: Bool
    let parsed: Int64
    let utc: Int64
    let isInst: Bool
    let tzOff: Int
    let tz: String
    let locale: String
    let explicitTz: String
    let perfDelta: Double
}

private struct MatrixModeSpec {
    let id: String
    let width: CGFloat
    let height: CGFloat
    let scheme: String
    let keyboardHeight: CGFloat
    let composerOnly: Bool
    let landscape: Bool
}

private struct CapturedTile {
    let viewId: String
    let page: String
    let passed: Bool
    let image: UIImage
}

private struct MatrixCellRecord: Encodable {
    let view_id: String
    let view: String
    let page: String
    let plugin: String
    let route: String
    let settle_ms: Int
    let timestamps: [String]
    let title: String
    let mode: String
    let width: Int
    let height: Int
    let theme: String
    let keyboard_open: Bool
    let passed: Bool
    let failures: [String]
    let file: String
    let bytes: Int
    let sha256: String
}

private struct MatrixSheetRecord: Encodable {
    let mode: String
    let file: String
    let tiles: Int
    let width: Int
    let height: Int
    let bytes: Int
    let sha256: String
}

private struct MatrixIndexReport: Encodable {
    let schema_version: Int
    let platform: String
    let device: String
    let os_version: String
    let asset_manifest_hash: String
    let seed_epoch_ms: Int64
    let timezone: String
    let locale: String
    let pages_total: Int
    let views_total: Int
    let pages: [String]
    let modes: [String]
    let contact_sheets: [MatrixSheetRecord]
    let cells: [MatrixCellRecord]
}

private final class MatrixImpHostHandler: NSObject, WKScriptMessageHandlerWithReply {
    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        replyHandler(["ok": true], nil)
    }
}

private final class MatrixFrameBridgeHandler: NSObject, WKScriptMessageHandlerWithReply {
    private let server: LoopbackAssetServer

    init(server: LoopbackAssetServer) {
        self.server = server
    }

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        if let dict = message.body as? [String: Any] {
            if let svg = dict["previewSvg"] as? String {
                server.setPreviewSVG(Data(svg.utf8))
            }
            if let cap = dict["cap"] as? String, let html = dict["html"] as? String {
                server.registerFrame(cap: cap, html: Data(html.utf8))
            }
        }
        replyHandler(true, nil)
    }
}

private final class MatrixNavigationTracker: NSObject, WKNavigationDelegate, WKUIDelegate {
    private(set) var activeNavigation: WKNavigation?
    private(set) var finished = false
    private(set) var terminated = false
    private(set) var failure: Error?

    var stateDescription: String {
        "finished=\(finished) terminated=\(terminated) failure=\(failure?.localizedDescription ?? "none")"
    }

    func begin(_ nav: WKNavigation?) {
        activeNavigation = nav
        finished = false
        terminated = false
        failure = nil
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        if activeNavigation == nil || navigation === activeNavigation {
            finished = true
        }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        if activeNavigation == nil || navigation === activeNavigation {
            failure = error
        }
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        if activeNavigation == nil || navigation === activeNavigation {
            failure = error
        }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        terminated = true
    }
}

/// Minimal loopback-only static asset server for `Bundle.main/ui-bundle` in XCTest.
/// Required because WebKit forbids `WKURLSchemeHandler` for `http`/`https`, while
/// `ImpHost`, `pages.ts` (`isPluginAssetUrl`), and `ImpFrame` (`okMintUrl`) strictly
/// enforce same-origin `http(s)://` URLs. All `/api/*` calls are served in-page by
/// `visual_matrix_seed.mjs` (only minted `/api/frame/<cap>` iframe documents and
/// static assets hit this listener).
private final class LoopbackAssetServer: @unchecked Sendable {
    private let bundleRoot: URL
    private let assetHash: String
    private let seedJS: Data
    private let bundledCSSData: Data
    private let queue = DispatchQueue(label: "impromptu.visual-matrix.loopback", qos: .userInitiated)
    private let lock = NSLock()
    private var listener: NWListener?
    private var indexHTML = Data()
    private var previewSVG = Data()
    private var frames: [String: Data] = [:]
    private var missing: [String] = []
    private var startResumed = false
    private(set) var port: UInt16 = 0

    init(bundleRoot: URL, assetHash: String, seedJS: Data) throws {
        self.bundleRoot = bundleRoot.resolvingSymlinksInPath()
        self.assetHash = assetHash
        self.seedJS = seedJS
        self.bundledCSSData = try Self.buildBundledCSS(bundleRoot: self.bundleRoot)
    }

    var missingPaths: [String] {
        lock.lock()
        defer { lock.unlock() }
        return missing
    }

    func setIndexHTML(_ html: String) {
        lock.lock()
        indexHTML = Data(html.utf8)
        lock.unlock()
    }

    func setPreviewSVG(_ data: Data) {
        lock.lock()
        previewSVG = data
        lock.unlock()
    }

    func registerFrame(cap: String, html: Data) {
        lock.lock()
        frames[cap] = html
        lock.unlock()
    }

    func start() async throws -> UInt16 {
        let params = NWParameters.tcp
        params.allowLocalEndpointReuse = true
        params.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
        let nw = try NWListener(using: params)
        self.listener = nw
        nw.newConnectionHandler = { [weak self] conn in
            self?.handle(conn)
        }
        return try await withCheckedThrowingContinuation { cont in
            nw.stateUpdateHandler = { [weak self] state in
                guard let self else { return }
                self.lock.lock()
                if self.startResumed {
                    self.lock.unlock()
                    return
                }
                switch state {
                case .ready:
                    if let p = nw.port?.rawValue, p > 0 {
                        self.startResumed = true
                        self.port = p
                        self.lock.unlock()
                        cont.resume(returning: p)
                    } else {
                        self.startResumed = true
                        self.lock.unlock()
                        cont.resume(throwing: URLError(.cannotConnectToHost))
                    }
                case .failed(let err):
                    self.startResumed = true
                    self.lock.unlock()
                    cont.resume(throwing: err)
                case .cancelled:
                    self.startResumed = true
                    self.lock.unlock()
                    cont.resume(throwing: URLError(.cancelled))
                default:
                    self.lock.unlock()
                }
            }
            nw.start(queue: queue)
        }
    }

    func stop() {
        listener?.cancel()
        listener = nil
    }

    private func handle(_ conn: NWConnection) {
        conn.start(queue: queue)
        receiveHeader(conn, buffer: Data())
    }

    private func receiveHeader(_ conn: NWConnection, buffer: Data) {
        conn.receive(minimumIncompleteLength: 1, maximumLength: 16_384) { [weak self] chunk, _, isComplete, error in
            guard let self else {
                conn.cancel()
                return
            }
            if error != nil {
                conn.cancel()
                return
            }
            var acc = buffer
            if let chunk { acc.append(chunk) }
            if let range = acc.range(of: Data("\r\n\r\n".utf8)) {
                let headerText = String(decoding: acc[..<range.lowerBound], as: UTF8.self)
                self.respond(to: headerText, on: conn)
                return
            }
            if isComplete || acc.count > 65_536 {
                conn.cancel()
                return
            }
            self.receiveHeader(conn, buffer: acc)
        }
    }

    private func respond(to headerText: String, on conn: NWConnection) {
        let firstLine = headerText.split(separator: "\r\n", maxSplits: 1).first.map(String.init) ?? ""
        let parts = firstLine.split(separator: " ")
        guard parts.count >= 2 else {
            send(status: 400, reason: "Bad Request", mime: "text/plain", body: Data(), headOnly: false, on: conn)
            return
        }
        let method = String(parts[0]).uppercased()
        let rawTarget = String(parts[1])
        let pathOnly = rawTarget.split(separator: "?", maxSplits: 1).first.map(String.init) ?? "/"
        let path = pathOnly.removingPercentEncoding ?? pathOnly
        let headOnly = method == "HEAD"

        if method == "OPTIONS" {
            send(status: 204, reason: "No Content", mime: "text/plain", body: Data(), headOnly: true, on: conn)
            return
        }
        guard method == "GET" || method == "HEAD" else {
            send(status: 405, reason: "Method Not Allowed", mime: "text/plain", body: Data(), headOnly: true, on: conn)
            return
        }
        if path == "/" || path == "/index.html" || path == "/shell.html" {
            lock.lock()
            let html = indexHTML
            lock.unlock()
            send(status: 200, reason: "OK", mime: "text/html; charset=utf-8", body: html, headOnly: headOnly, on: conn)
            return
        }
        if path == "/favicon.ico" {
            send(status: 204, reason: "No Content", mime: "text/plain", body: Data(), headOnly: true, on: conn)
            return
        }
        if path == "/sw.js" {
            let body = Data("// no-op service worker for visual matrix\n".utf8)
            send(status: 200, reason: "OK", mime: "text/javascript; charset=utf-8", body: body, headOnly: headOnly, on: conn)
            return
        }
        if path == "/config.json" {
            let body = Data("{\"stores\":[]}".utf8)
            send(status: 200, reason: "OK", mime: "application/json; charset=utf-8", body: body, headOnly: headOnly, on: conn)
            return
        }
        if path == "/__test__/visual_matrix_seed.mjs" {
            send(status: 200, reason: "OK", mime: "text/javascript; charset=utf-8", body: seedJS, headOnly: headOnly, on: conn)
            return
        }
        if path == "/api/frame-preview.svg" || path.hasPrefix("/plugin-assets/computer/\(assetHash)/live/") {
            lock.lock()
            let svg = previewSVG
            lock.unlock()
            send(status: 200, reason: "OK", mime: "image/svg+xml", body: svg, headOnly: headOnly, on: conn)
            return
        }
        if path.hasPrefix("/api/frame/") {
            let cap = String(path.dropFirst("/api/frame/".count))
            lock.lock()
            let html = frames[cap]
            lock.unlock()
            if let html {
                send(status: 200, reason: "OK", mime: "text/html; charset=utf-8", body: html, headOnly: headOnly, on: conn)
                return
            }
        }
        let uiPrefix = "/assets/\(assetHash)/ui/"
        if path.hasPrefix(uiPrefix) {
            let rel = String(path.dropFirst(uiPrefix.count))
            if rel == "bundle.css" {
                send(status: 200, reason: "OK", mime: "text/css; charset=utf-8", body: bundledCSSData, headOnly: headOnly, on: conn)
                return
            }
            if rel == "theme.css" || rel == "boot.css" || rel == "boot.js",
               let url = resolve(relativePath: "ui/dist/\(rel)"),
               let data = try? Data(contentsOf: url) {
                send(status: 200, reason: "OK", mime: Self.mime(for: url.pathExtension), body: data, headOnly: headOnly, on: conn)
                return
            }
            if let url = resolve(relativePath: "ui/\(rel)"),
               let data = try? Data(contentsOf: url) {
                send(status: 200, reason: "OK", mime: Self.mime(for: url.pathExtension), body: data, headOnly: headOnly, on: conn)
                return
            }
        }
        if path.hasPrefix("/plugin-assets/") {
            let rest = String(path.dropFirst("/plugin-assets/".count))
            let segs = rest.split(separator: "/", maxSplits: 2, omittingEmptySubsequences: false)
            if segs.count == 3, String(segs[1]) == assetHash {
                let plugin = String(segs[0])
                let rel = String(segs[2])
                if let url = resolve(relativePath: "plugins/\(plugin)/\(rel)"),
                   let data = try? Data(contentsOf: url) {
                    send(status: 200, reason: "OK", mime: Self.mime(for: url.pathExtension), body: data, headOnly: headOnly, on: conn)
                    return
                }
            }
        }
        lock.lock()
        let entry = "\(method) \(path)"
        if !missing.contains(entry) { missing.append(entry) }
        lock.unlock()
        send(status: 404, reason: "Not Found", mime: "application/json", body: Data("{\"error\":\"not found\"}".utf8), headOnly: headOnly, on: conn)
    }

    private func send(status: Int, reason: String, mime: String, body: Data, headOnly: Bool, on conn: NWConnection) {
        let headers = [
            "HTTP/1.1 \(status) \(reason)",
            "Content-Type: \(mime)",
            "Content-Length: \(body.count)",
            "Access-Control-Allow-Origin: *",
            "Cache-Control: no-store",
            "Connection: close",
            "",
            "",
        ].joined(separator: "\r\n")
        var payload = Data(headers.utf8)
        if !headOnly { payload.append(body) }
        conn.send(content: payload, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in
            conn.cancel()
        })
    }

    private func resolve(relativePath: String) -> URL? {
        guard !relativePath.isEmpty, !relativePath.contains("..") else { return nil }
        var candidates: [String] = []
        if relativePath.hasSuffix(".js") {
            for prefix in ["ui/components/", "ui/core/", "ui/theme/"] where relativePath.hasPrefix(prefix) {
                let tail = String(relativePath.dropFirst(prefix.count))
                if let slash = tail.lastIndex(of: "/") {
                    let dir = tail[..<slash]
                    let file = tail[tail.index(after: slash)...]
                    candidates.append("\(prefix)\(dir)/dist/\(file)")
                }
                candidates.append("\(prefix)dist/\(tail)")
            }
        }
        candidates.append(relativePath)
        let rootPrefix = bundleRoot.path.hasSuffix("/") ? bundleRoot.path : bundleRoot.path + "/"
        for candidate in candidates {
            let resolved = bundleRoot.appendingPathComponent(candidate).resolvingSymlinksInPath()
            var isDir: ObjCBool = false
            if resolved.path.hasPrefix(rootPrefix),
               FileManager.default.fileExists(atPath: resolved.path, isDirectory: &isDir),
               !isDir.boolValue {
                return resolved
            }
        }
        return nil
    }

    private static func buildBundledCSS(bundleRoot: URL) throws -> Data {
        var out = Data()
        for fixed in ["ui/dist/theme.css", "ui/theme/themes/warm-paper.css", "ui/theme/themes/terminal-one-dark.css", "ui/dist/boot.css"] {
            let url = bundleRoot.appendingPathComponent(fixed)
            if fixed.hasPrefix("ui/dist/") {
                out.append(try Data(contentsOf: url))
                out.append(0x0A)
            } else if let data = try? Data(contentsOf: url) {
                out.append(data)
                out.append(0x0A)
            }
        }
        let compDir = bundleRoot.appendingPathComponent("ui/components", isDirectory: true)
        let names = ((try? FileManager.default.contentsOfDirectory(atPath: compDir.path)) ?? [])
            .filter { $0.hasSuffix(".css") }
            .sorted()
        for name in names {
            out.append(try Data(contentsOf: compDir.appendingPathComponent(name)))
            out.append(0x0A)
        }
        return out
    }

    private static func mime(for ext: String) -> String {
        switch ext.lowercased() {
        case "css": return "text/css; charset=utf-8"
        case "js", "mjs": return "text/javascript; charset=utf-8"
        case "html": return "text/html; charset=utf-8"
        case "json": return "application/json; charset=utf-8"
        case "svg": return "image/svg+xml"
        case "png": return "image/png"
        case "woff2": return "font/woff2"
        default: return "application/octet-stream"
        }
    }
}

/// Boots the real shipped Workbench (`Bundle.main/ui-bundle`) inside the production
/// `WebViewShell` + `ImpHost` `WKWebView` and captures a deterministic PNG screenshot
/// matrix + stitched contact sheets + `ios-visual-matrix.json` across every view in
/// `tools/verify/visual_matrix.json` (Portrait Dark, Portrait Light, Keyboard Open on
/// composer views, and Landscape Dark).
@MainActor
final class VisualMatrixTests: XCTestCase {
    private static let frameHandlerName = "__impMatrixFrame"
    // Retain the window after the test hides it so iOS 26/27 does not tear down
    // idle window state machines while sibling XCTests run.
    private static var retainedWindow: UIWindow?

    private static let modeSpecs: [String: MatrixModeSpec] = [
        "portrait-dark": MatrixModeSpec(
            id: "portrait-dark", width: 402, height: 874, scheme: "dark",
            keyboardHeight: 0, composerOnly: false, landscape: false
        ),
        "portrait-light": MatrixModeSpec(
            id: "portrait-light", width: 402, height: 874, scheme: "light",
            keyboardHeight: 0, composerOnly: false, landscape: false
        ),
        "portrait-dark-kb": MatrixModeSpec(
            id: "portrait-dark-kb", width: 402, height: 874, scheme: "dark",
            keyboardHeight: 396, composerOnly: true, landscape: false
        ),
        "landscape-dark": MatrixModeSpec(
            id: "landscape-dark", width: 874, height: 402, scheme: "dark",
            keyboardHeight: 0, composerOnly: false, landscape: true
        ),
    ]

    func testFullViewVisualMatrix() async throws {
        let testBundle = Bundle(for: Self.self)
        let matrixURL = try XCTUnwrap(
            testBundle.url(forResource: "visual_matrix", withExtension: "json"),
            "Missing visual_matrix.json in ImpromptuTests bundle (run stage_test_fixtures.sh)"
        )
        let seedURL = try XCTUnwrap(
            testBundle.url(forResource: "visual_matrix_seed", withExtension: "mjs"),
            "Missing visual_matrix_seed.mjs in ImpromptuTests bundle"
        )
        let pluginsURL = try XCTUnwrap(
            testBundle.url(forResource: "visual_matrix_plugins", withExtension: "json"),
            "Missing visual_matrix_plugins.json in ImpromptuTests bundle"
        )

        let manifest = try JSONDecoder().decode(VisualMatrixManifest.self, from: Data(contentsOf: matrixURL))
        XCTAssertEqual(manifest.schema_version, 1)
        let iosViews = manifest.views.filter(\.ios)
        XCTAssertFalse(iosViews.isEmpty, "visual_matrix.json must declare iOS views")

        let bundleRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        let assetMfURL = bundleRoot.appendingPathComponent("ui/dist/asset_manifest.json")
        let assetMfObj = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: assetMfURL)) as? [String: Any],
            "Missing or invalid ui/dist/asset_manifest.json at \(assetMfURL.path)"
        )
        let assetHash = try XCTUnwrap(assetMfObj["asset_manifest_hash"] as? String)

        let rawPlugins = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: pluginsURL)) as? [[String: Any]],
            "Invalid visual_matrix_plugins.json"
        )
        var enabledEntries: [[String: Any]] = []
        var discoveredPages = Set<String>()
        for rec in rawPlugins {
            let name = try XCTUnwrap(rec["name"] as? String)
            let pluginDir = bundleRoot.appendingPathComponent("plugins/\(name)", isDirectory: true)
            XCTAssertTrue(
                FileManager.default.fileExists(atPath: pluginDir.path),
                "Missing bundled plugin directory \(pluginDir.path) in Bundle.main/ui-bundle"
            )
            if let me = rec["manifestEntry"] as? [String: Any] {
                enabledEntries.append(me)
            }
            for pg in (rec["pages"] as? [[String: Any]]) ?? [] {
                if let pid = pg["id"] as? String {
                    discoveredPages.insert(pid)
                }
            }
        }
        let sortedPages = discoveredPages.sorted()
        let matrixPages = Set(iosViews.map(\.page)).sorted()
        XCTAssertEqual(
            matrixPages,
            sortedPages,
            "visual_matrix.json (ios=true) must match every discovered [[ui.pages]] entry"
        )

        let mvpManifest: [String: Any] = [
            "ok": true,
            "ui_version": assetHash,
            "asset_manifest_hash": assetHash,
            "shell_url": "/shell.html",
            "user_name": "tester",
            "viewer_principal": "human:tester",
            "auth_required": false,
            "feedback_destination": true,
            "disabled": [],
            "enabled": enabledEntries,
        ]
        let mvpJSON = String(
            decoding: try JSONSerialization.data(withJSONObject: mvpManifest, options: [.sortedKeys]),
            as: UTF8.self
        ).replacingOccurrences(of: "<", with: "\\u003c")

        let seedData = try Data(contentsOf: seedURL)
        let clockScript = try Self.makeDeterministicClockScript(
            seedSource: String(decoding: seedData, as: UTF8.self),
            epochMs: manifest.seed_epoch_ms,
            timeZone: manifest.timezone,
            locale: manifest.locale
        )
        let server = try LoopbackAssetServer(
            bundleRoot: bundleRoot,
            assetHash: assetHash,
            seedJS: seedData
        )
        let port = try await server.start()
        defer { server.stop() }
        let origin = "http://127.0.0.1:\(port)"
        server.setIndexHTML(Self.makeHTML(origin: origin, assetHash: assetHash, mvpJSON: mvpJSON))

        let scene = try await activeWindowScene()
        let previousKeyWindow = scene.windows.first(where: { $0.isKeyWindow })
        let window = UIWindow(windowScene: scene)
        window.overrideUserInterfaceStyle = .dark
        let vc = UIViewController()
        vc.view.backgroundColor = .black
        vc.view.clipsToBounds = false
        window.rootViewController = vc
        window.makeKeyAndVisible()
        vc.view.layoutIfNeeded()
        let usedSyntheticSafeArea = vc.view.safeAreaInsets.top == 0
        if usedSyntheticSafeArea {
            vc.additionalSafeAreaInsets = UIEdgeInsets(top: 59, left: 0, bottom: 34, right: 0)
            vc.view.layoutIfNeeded()
        }
        Self.retainedWindow = window

        let paired = try NormalizedServerURL.parse(origin, requireExplicitScheme: true)
        let ucc = WKUserContentController()
        ucc.addScriptMessageHandler(MatrixImpHostHandler(), contentWorld: .page, name: ImpromptuConstants.impHostHandlerName)
        ucc.addScriptMessageHandler(MatrixFrameBridgeHandler(server: server), contentWorld: .page, name: Self.frameHandlerName)
        let sa = vc.view.safeAreaInsets
        let bootstrap = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "__imp_matrix_ev",
            eventToken: "imp_matrix_tok",
            initialInsets: SafeInsets(
                top: Double(sa.top), right: Double(sa.right),
                bottom: Double(sa.bottom), left: Double(sa.left), keyboard: 0
            ),
            enableOfflineBootGuard: false
        )
        ucc.addUserScript(WKUserScript(source: clockScript, injectionTime: .atDocumentStart, forMainFrameOnly: false))
        ucc.addUserScript(WKUserScript(source: bootstrap, injectionTime: .atDocumentStart, forMainFrameOnly: true))

        let config = WebViewShell.makeConfiguration(dataStore: .nonPersistent(), userContentController: ucc)
        let nav = MatrixNavigationTracker()
        let pinner = PinnedWebViewScrollDelegate()
        let wv = WebViewShell.makeWebView(
            configuration: config,
            surfaceColor: .black,
            navigationDelegate: nav,
            uiDelegate: nav,
            scrollPinner: pinner
        )
        wv.translatesAutoresizingMaskIntoConstraints = true
        wv.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        vc.view.addSubview(wv)
        defer {
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: .portrait)) { _ in }
            WebViewShell.teardown(
                wv,
                handlerNames: [ImpromptuConstants.impHostHandlerName, Self.frameHandlerName],
                scrollPinner: pinner
            )
            window.isHidden = true
            previousKeyWindow?.makeKeyAndVisible()
        }

        nav.begin(wv.load(URLRequest(url: try XCTUnwrap(URL(string: "\(origin)/")))))
        let bootDeadline = Date().addingTimeInterval(60)
        var booted = false
        while Date() < bootDeadline && !nav.terminated {
            if let err = nav.failure {
                XCTFail("VisualMatrix navigation failed: \(err)")
                throw err
            }
            if nav.finished,
               let ok = try? await wv.evaluateJavaScript(
                   "Boolean(window.__matrixReady && window.__impWorkbench && window.__impWorkbench.pages?.peek?.().length > 0)"
               ) as? Bool,
               ok {
                booted = true
                break
            }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
        let bootErrs = (try? await wv.evaluateJavaScript("JSON.stringify(window.__errs || [])") as? String) ?? "[]"
        XCTAssertTrue(
            booted,
            "Real Workbench failed to boot: \(nav.stateDescription) errs=\(bootErrs) missing=\(server.missingPaths)"
        )
        guard booted else { return }

        let runtimePagesVal = try await wv.evaluateJavaScript(
            "JSON.stringify(window.__impWorkbench.pages.peek().map((p) => p.id).sort())"
        )
        let runtimePagesRaw = try XCTUnwrap(runtimePagesVal as? String)
        let runtimePages = try JSONDecoder().decode([String].self, from: Data(runtimePagesRaw.utf8))
        XCTAssertEqual(runtimePages, sortedPages, "runtime wb.pages must match every discovered [[ui.pages]] entry")

        let clockProbeVal = try await wv.callAsyncJavaScript("""
        const p0 = performance.now();
        const nowBefore = Date.now();
        await new Promise((r) => setTimeout(r, 15));
        const perfDelta = performance.now() - p0;
        const ro = Intl.DateTimeFormat().resolvedOptions();
        const meta = window.__matrixClockMeta || {};
        return JSON.stringify({
          seedEpochMs: meta.epochMs,
          seedTimezone: meta.timezone,
          seedLocale: meta.locale,
          nowBefore,
          nowAfter: Date.now(),
          ctor0: new Date().getTime(),
          ctorMs: new Date(1700000000000).getTime(),
          ctorParts: new Date(2026, 0, 2, 3, 4, 5, 6).toISOString(),
          ctorUndefNaN: Number.isNaN(new Date(undefined).getTime()),
          parsed: Date.parse('2026-12-31T18:00:00.000Z'),
          utc: Date.UTC(2026, 11, 31, 18, 0, 0),
          isInst: new Date() instanceof Date && new Date(0) instanceof Date,
          tzOff: new Date().getTimezoneOffset(),
          tz: ro.timeZone,
          locale: ro.locale,
          explicitTz: new Intl.DateTimeFormat('en-CA', { timeZone: 'America/New_York' }).resolvedOptions().timeZone,
          perfDelta,
        });
        """, contentWorld: .page)
        let clockProbeRaw = try XCTUnwrap(clockProbeVal as? String)
        let clockProbe = try JSONDecoder().decode(MatrixClockProbe.self, from: Data(clockProbeRaw.utf8))
        XCTAssertEqual(clockProbe.seedEpochMs, manifest.seed_epoch_ms)
        XCTAssertEqual(clockProbe.seedTimezone, manifest.timezone)
        XCTAssertEqual(clockProbe.seedLocale, manifest.locale)
        XCTAssertEqual(clockProbe.nowBefore, manifest.seed_epoch_ms)
        XCTAssertEqual(clockProbe.nowAfter, manifest.seed_epoch_ms)
        XCTAssertEqual(clockProbe.ctor0, manifest.seed_epoch_ms)
        XCTAssertEqual(clockProbe.ctorMs, 1_700_000_000_000)
        XCTAssertEqual(clockProbe.ctorParts, "2026-01-02T03:04:05.006Z")
        XCTAssertTrue(clockProbe.ctorUndefNaN)
        XCTAssertEqual(clockProbe.parsed, manifest.seed_epoch_ms)
        XCTAssertEqual(clockProbe.utc, manifest.seed_epoch_ms)
        XCTAssertTrue(clockProbe.isInst)
        XCTAssertEqual(clockProbe.tzOff, 0)
        XCTAssertEqual(clockProbe.tz, manifest.timezone)
        XCTAssertEqual(clockProbe.locale, manifest.locale)
        XCTAssertEqual(clockProbe.explicitTz, "America/New_York")
        XCTAssertGreaterThan(clockProbe.perfDelta, 0, "performance.now() must remain monotonic")

        let outDir = Self.resolveOutputDirectory()
        if let outDir {
            try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)
            print("[VisualMatrixTests] Exporting PNG matrix to \(outDir.path)")
        }

        let modes = try manifest.ios_modes.map { id in
            try XCTUnwrap(Self.modeSpecs[id], "Unknown ios_mode \(id) in visual_matrix.json")
        }

        var cellRecords: [MatrixCellRecord] = []
        var sheetRecords: [MatrixSheetRecord] = []
        var allFailures: [String] = []

        for mode in modes {
            let rotated = await applyMode(mode, scene: scene, window: window, vc: vc, wv: wv, usedSyntheticSafeArea: usedSyntheticSafeArea)
            _ = rotated
            let modeViews = mode.composerOnly ? iosViews.filter(\.composer) : iosViews
            var tiles: [CapturedTile] = []

            for view in modeViews {
                let audit = try await navigateAndAudit(view: view, mode: mode, wv: wv)
                var cellFailures: [String] = []
                let tag = "[\(mode.id)/\(view.id)]"
                if !audit.mounted {
                    cellFailures.append("\(tag) mount failed: \(audit.error ?? "timeout")")
                } else {
                    if view.mode == "module", let expect = view.expect_text, !expect.isEmpty, !audit.seedMatched {
                        cellFailures.append("\(tag) missing seeded content: \(expect)")
                    }
                    if audit.docOverflowPx > 1 {
                        cellFailures.append("\(tag) doc horizontal overflow: \(audit.docOverflowPx)px")
                    }
                    if audit.viewRightBleedPx > 1 {
                        cellFailures.append("\(tag) view right bleed: \(audit.viewRightBleedPx)px")
                    }
                    if audit.viewOverflowPx > 1 {
                        cellFailures.append("\(tag) view horizontal overflow: \(audit.viewOverflowPx)px")
                    }
                    if mode.keyboardHeight > 0 {
                        let vvH = Int(mode.height - mode.keyboardHeight)
                        if !audit.kbOpen {
                            cellFailures.append("\(tag) expected data-kb-open at vv.height=\(vvH)")
                        }
                        if let bot = audit.barBottom, bot > vvH + 1 {
                            cellFailures.append("\(tag) omnibox barBottom=\(bot) > vv.height=\(vvH)")
                        }
                    }
                }
                allFailures.append(contentsOf: cellFailures)
                let passed = cellFailures.isEmpty

                let rawShot = try await captureSnapshot(wv: wv, mode: mode)
                let png = try XCTUnwrap(rawShot.pngData(), "Failed to encode PNG for \(tag)")
                XCTAssertGreaterThan(png.count, 1024, "\(tag) screenshot PNG unexpectedly tiny (\(png.count) bytes)")
                let filename = "ios__\(mode.id)__\(view.id).png"
                let digest = Self.sha256Hex(png)
                try emitArtifact(data: png, filename: filename, uti: "public.png", outDir: outDir)

                tiles.append(CapturedTile(viewId: view.id, page: view.page, passed: passed, image: rawShot))
                cellRecords.append(MatrixCellRecord(
                    view_id: view.id,
                    view: view.id,
                    page: view.page,
                    plugin: view.plugin,
                    route: audit.route,
                    settle_ms: audit.settleMs,
                    timestamps: audit.timestamps,
                    title: view.title,
                    mode: mode.id,
                    width: Int(mode.width),
                    height: Int(mode.height),
                    theme: mode.scheme,
                    keyboard_open: mode.keyboardHeight > 0,
                    passed: passed,
                    failures: cellFailures,
                    file: filename,
                    bytes: png.count,
                    sha256: digest
                ))
            }

            if !tiles.isEmpty {
                let sheet = Self.renderContactSheet(mode: mode, tiles: tiles)
                let sheetPNG = try XCTUnwrap(sheet.pngData(), "Failed to encode contact sheet for \(mode.id)")
                let sheetName = "contact-sheet-\(mode.id).png"
                let digest = Self.sha256Hex(sheetPNG)
                try emitArtifact(data: sheetPNG, filename: sheetName, uti: "public.png", outDir: outDir)
                print("[VisualMatrixTests] SHEET \(sheetName) sha256=\(digest) bytes=\(sheetPNG.count) tiles=\(tiles.count)")
                sheetRecords.append(MatrixSheetRecord(
                    mode: mode.id,
                    file: sheetName,
                    tiles: tiles.count,
                    width: Int(sheet.size.width),
                    height: Int(sheet.size.height),
                    bytes: sheetPNG.count,
                    sha256: digest
                ))
            }
        }

        let report = MatrixIndexReport(
            schema_version: 1,
            platform: "ios-simulator",
            device: UIDevice.current.name,
            os_version: UIDevice.current.systemVersion,
            asset_manifest_hash: assetHash,
            seed_epoch_ms: manifest.seed_epoch_ms,
            timezone: manifest.timezone,
            locale: manifest.locale,
            pages_total: sortedPages.count,
            views_total: iosViews.count,
            pages: sortedPages,
            modes: modes.map(\.id),
            contact_sheets: sheetRecords,
            cells: cellRecords
        )
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        var reportData = try encoder.encode(report)
        reportData.append(0x0A)
        let reportDigest = Self.sha256Hex(reportData)
        let totalTimestamps = cellRecords.reduce(0) { $0 + $1.timestamps.count }
        try emitArtifact(data: reportData, filename: "ios-visual-matrix.json", uti: "public.json", outDir: outDir)
        print("[VisualMatrixTests] INDEX ios-visual-matrix.json sha256=\(reportDigest) bytes=\(reportData.count) pages=\(sortedPages.count) views=\(iosViews.count) cells=\(cellRecords.count) sheets=\(sheetRecords.count) seed_epoch_ms=\(manifest.seed_epoch_ms) tz=\(manifest.timezone) locale=\(manifest.locale) timestamps=\(totalTimestamps)")

        let endNowRaw = try await wv.evaluateJavaScript("String(Date.now())") as? String
        XCTAssertEqual(endNowRaw, String(manifest.seed_epoch_ms), "Date.now() drifted during iOS visual matrix")
        XCTAssertGreaterThan(totalTimestamps, 0, "Expected >= 1 rendered timestamp across iOS visual matrix")
        let darkByView = Dictionary(
            uniqueKeysWithValues: cellRecords.filter { $0.mode == "portrait-dark" }.map { ($0.view_id, $0) }
        )
        for lightCell in cellRecords where lightCell.mode == "portrait-light" {
            if let darkCell = darkByView[lightCell.view_id] {
                XCTAssertEqual(lightCell.plugin, darkCell.plugin, "plugin drift for \(lightCell.view_id)")
                XCTAssertEqual(lightCell.route, darkCell.route, "route drift for \(lightCell.view_id)")
                XCTAssertEqual(lightCell.timestamps, darkCell.timestamps, "timestamp drift for \(lightCell.view_id)")
            }
        }

        let jsErrsRaw = (try? await wv.evaluateJavaScript("JSON.stringify(window.__errs || [])") as? String) ?? "[]"
        let jsErrs = (try? JSONDecoder().decode([String].self, from: Data(jsErrsRaw.utf8))) ?? []
        let unmappedRaw = (try? await wv.evaluateJavaScript("JSON.stringify(window.__unmapped || [])") as? String) ?? "[]"
        let unmapped = (try? JSONDecoder().decode([String].self, from: Data(unmappedRaw.utf8))) ?? []

        // Wait for the scene to settle back in portrait before sibling XCTests run.
        if vc.view.bounds.width > vc.view.bounds.height {
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: .portrait)) { _ in }
            let restoreDeadline = Date().addingTimeInterval(3.0)
            while Date() < restoreDeadline && vc.view.bounds.width > vc.view.bounds.height {
                try? await Task.sleep(nanoseconds: 50_000_000)
            }
        }

        XCTAssertEqual(server.missingPaths, [], "Missing bundled assets on loopback server: \(server.missingPaths)")
        XCTAssertEqual(unmapped, [], "Unmapped /api/* calls in visual_matrix_seed.mjs: \(unmapped)")
        XCTAssertEqual(jsErrs, [], "Unexpected JS/console errors during visual matrix: \(jsErrs)")
        XCTAssertEqual(allFailures, [], "Visual matrix cell failures:\n" + allFailures.joined(separator: "\n"))
    }

    private func applyMode(
        _ mode: MatrixModeSpec,
        scene: UIWindowScene,
        window: UIWindow,
        vc: UIViewController,
        wv: WKWebView,
        usedSyntheticSafeArea: Bool
    ) async -> Bool {
        let isDark = mode.scheme == "dark"
        window.overrideUserInterfaceStyle = isDark ? .dark : .light
        let bg: UIColor = isDark ? .black : .white
        vc.view.backgroundColor = bg
        WebViewShell.applySurfaceColor(bg, to: wv)

        var rotated = false
        if mode.landscape {
            if usedSyntheticSafeArea {
                vc.additionalSafeAreaInsets = UIEdgeInsets(top: 0, left: 59, bottom: 21, right: 59)
            }
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: .landscapeRight)) { _ in }
            let rotDeadline = Date().addingTimeInterval(2.0)
            while Date() < rotDeadline {
                if vc.view.bounds.width > vc.view.bounds.height {
                    rotated = true
                    break
                }
                try? await Task.sleep(nanoseconds: 50_000_000)
            }
            // If the simulator scene stayed portrait, place below the portrait top safe area
            // so env(safe-area-inset-top) is 0 like a real landscape iPhone.
            wv.frame = rotated
                ? CGRect(x: 0, y: 0, width: mode.width, height: mode.height)
                : CGRect(x: 0, y: 100, width: mode.width, height: mode.height)
        } else {
            if usedSyntheticSafeArea {
                vc.additionalSafeAreaInsets = UIEdgeInsets(top: 59, left: 0, bottom: 34, right: 0)
            }
            if vc.view.bounds.width > vc.view.bounds.height {
                scene.requestGeometryUpdate(.iOS(interfaceOrientations: .portrait)) { _ in }
                let rotDeadline = Date().addingTimeInterval(2.0)
                while Date() < rotDeadline && vc.view.bounds.width > vc.view.bounds.height {
                    try? await Task.sleep(nanoseconds: 50_000_000)
                }
            }
            wv.frame = CGRect(x: 0, y: 0, width: mode.width, height: mode.height)
        }
        vc.view.setNeedsLayout()
        vc.view.layoutIfNeeded()
        wv.setNeedsLayout()
        wv.layoutIfNeeded()

        let w = Int(mode.width)
        let h = Int(mode.height)
        let vvH = Int(mode.height - mode.keyboardHeight)
        let sizeDeadline = Date().addingTimeInterval(8.0)
        while Date() < sizeDeadline {
            if let ok = try? await wv.evaluateJavaScript("window.innerWidth === \(w) && window.innerHeight === \(h)") as? Bool, ok {
                break
            }
            try? await Task.sleep(nanoseconds: 50_000_000)
        }

        _ = try? await wv.callAsyncJavaScript("""
        window.__matrixScheme = scheme;
        const themeMod = await import('@imp/theme');
        themeMod.setTheme({ theme: 'default', scheme, contrast: 'normal' }, { persist: false });
        document.documentElement.dataset.scheme = scheme;
        document.documentElement.style.colorScheme = scheme;
        window.__vvState.width = w;
        window.__vvState.height = vvH;
        window.dispatchEvent(new Event('resize'));
        window.__vvTarget.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        """, arguments: ["scheme": mode.scheme, "w": w, "vvH": vvH], contentWorld: .page)
        return rotated
    }

    private func navigateAndAudit(view: VisualMatrixView, mode: MatrixModeSpec, wv: WKWebView) async throws -> MatrixCellAudit {
        let params: [String: String] = view.params ?? [:]
        let vvH = Int(mode.height - mode.keyboardHeight)
        let raw = try await wv.callAsyncJavaScript("""
        const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const settleStart = performance.now();
        const wb = window.__impWorkbench;
        if (document.activeElement && typeof document.activeElement.blur === 'function') {
          document.activeElement.blur();
        }
        wb.closeDetail?.();
        if (params && Object.keys(params).length > 0) wb.navigateView(pageId, params);
        else wb.navigateView(pageId);

        const mountEnd = performance.now() + 8000;
        let root = null;
        let mounted = false;
        while (performance.now() < mountEnd) {
          if (wb.view.peek() === pageId) {
            const cand = document.querySelector('[data-wb-view=' + JSON.stringify(pageId) + ']');
            if (cand && !cand.hidden) {
              if (viewMode === 'frame') {
                if (cand.querySelector('imp-frame, iframe, imp-state-card')) { root = cand; mounted = true; break; }
              } else {
                const slot = cand.querySelector('[data-widget-slot]');
                if (slot && slot.childElementCount > 0) { root = cand; mounted = true; break; }
              }
            }
          }
          await sleep(40);
        }
        if (!mounted || !root) {
          return JSON.stringify({
            mounted: false, seedMatched: false, docOverflowPx: 0, viewOverflowPx: 0, viewRightBleedPx: 0,
            kbOpen: false, barBottom: null, navMode: '', innerWidth: window.innerWidth, innerHeight: window.innerHeight,
            route: location.pathname + location.search + location.hash,
            settleMs: Math.round(performance.now() - settleStart),
            timestamps: [],
            error: 'active=' + String(wb.view.peek())
          });
        }

        let seedMatched = true;
        if (viewMode === 'module' && expectText) {
          seedMatched = false;
          const needle = expectText.toLowerCase();
          const end = performance.now() + 4500;
          while (performance.now() < end) {
            const txt = ((root.innerText || root.textContent) || '').toLowerCase();
            const bodyTxt = isDetail ? (document.body.innerText || '').toLowerCase() : '';
            if (txt.includes(needle) || bodyTxt.includes(needle)) { seedMatched = true; break; }
            await sleep(40);
          }
        } else if (viewMode === 'frame') {
          const end = performance.now() + 2000;
          while (performance.now() < end) {
            const fr = root.querySelector('imp-frame');
            if (fr && (fr.getAttribute('data-state') === 'ready' || fr.hasAttribute('data-ready'))) break;
            await sleep(30);
          }
        }

        if (kbMode) {
          window.__vvState.height = vvH;
          window.__vvTarget.dispatchEvent(new Event('resize'));
          const inp = document.querySelector('#workbench-omnibox .imp-omnibox-input');
          if (inp && typeof inp.focus === 'function') inp.focus();
          for (let i = 0; i < 8; i += 1) {
            await raf2();
            if (document.getElementById('shell')?.hasAttribute('data-kb-open')) break;
          }
        }

        await window.__impMatrixSettle(root, { includeBody: Boolean(isDetail), animTimeoutMs: 500 });
        const settleMs = Math.round(performance.now() - settleStart);
        const route = location.pathname + location.search + location.hash;
        const timestamps = window.__impMatrixTimestamps(root, { includeBody: Boolean(isDetail) });

        const vw = window.innerWidth;
        const vr = root.getBoundingClientRect();
        const docOverflowPx = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);
        const viewRightBleedPx = Math.max(0, Math.round(vr.right - vw));
        const viewOverflowPx = Math.max(0, root.scrollWidth - root.clientWidth);
        const sh = document.getElementById('shell');
        const bar = document.querySelector('#workbench-omnibox [data-part="bar"]');
        const bb = document.querySelector('.imp-wb-bottombar');
        return JSON.stringify({
          mounted: true,
          seedMatched,
          docOverflowPx,
          viewOverflowPx,
          viewRightBleedPx,
          kbOpen: Boolean(sh && sh.hasAttribute('data-kb-open')),
          barBottom: bar ? Math.round(bar.getBoundingClientRect().bottom) : null,
          navMode: bb?.dataset?.navMode || '',
          innerWidth: window.innerWidth,
          innerHeight: window.innerHeight,
          route,
          settleMs,
          timestamps,
          error: null
        });
        """, arguments: [
            "pageId": view.page,
            "viewMode": view.mode,
            "params": params,
            "expectText": view.expect_text ?? "",
            "isDetail": view.detail ?? false,
            "kbMode": mode.keyboardHeight > 0,
            "vvH": vvH,
        ], contentWorld: .page)
        let json = try XCTUnwrap(raw as? String)
        return try JSONDecoder().decode(MatrixCellAudit.self, from: Data(json.utf8))
    }

    private func captureSnapshot(wv: WKWebView, mode: MatrixModeSpec) async throws -> UIImage {
        let cfg = WKSnapshotConfiguration()
        cfg.rect = CGRect(x: 0, y: 0, width: mode.width, height: mode.height)
        cfg.snapshotWidth = NSNumber(value: Double(mode.width))
        cfg.afterScreenUpdates = true
        let snap = try await wv.takeSnapshot(configuration: cfg)

        // Normalize to crisp 2x pixels (independent of 2x/3x simulator scale) and,
        // in keyboard-open mode, mark the simulated keyboard region below vv.height.
        let fmt = UIGraphicsImageRendererFormat()
        fmt.scale = 2.0
        fmt.opaque = true
        let size = CGSize(width: mode.width, height: mode.height)
        return UIGraphicsImageRenderer(size: size, format: fmt).image { ctx in
            snap.draw(in: CGRect(origin: .zero, size: size))
            if mode.keyboardHeight > 0 {
                let kbY = mode.height - mode.keyboardHeight
                let kbRect = CGRect(x: 0, y: kbY, width: mode.width, height: mode.keyboardHeight)
                UIColor(red: 0.14, green: 0.15, blue: 0.18, alpha: 0.88).setFill()
                ctx.fill(kbRect)
                UIColor(red: 0.45, green: 0.52, blue: 0.65, alpha: 0.9).setFill()
                ctx.fill(CGRect(x: 0, y: kbY, width: mode.width, height: 1))
                let label = "Simulated iOS Keyboard (\(Int(mode.keyboardHeight)) pt · vv.height = \(Int(kbY)))"
                let attrs: [NSAttributedString.Key: Any] = [
                    .font: UIFont.monospacedSystemFont(ofSize: 12, weight: .medium),
                    .foregroundColor: UIColor(white: 0.78, alpha: 1.0),
                ]
                let textSize = (label as NSString).size(withAttributes: attrs)
                (label as NSString).draw(
                    at: CGPoint(x: (mode.width - textSize.width) / 2, y: kbY + (mode.keyboardHeight - textSize.height) / 2),
                    withAttributes: attrs
                )
            }
        }
    }

    private static func renderContactSheet(mode: MatrixModeSpec, tiles: [CapturedTile]) -> UIImage {
        let cols: Int
        let tileW: CGFloat
        if mode.landscape {
            cols = 3
            tileW = 500
        } else if tiles.count <= 4 {
            cols = max(1, tiles.count)
            tileW = 340
        } else {
            cols = 5
            tileW = 280
        }
        let tileH = (tileW * mode.height / mode.width).rounded()
        let pad: CGFloat = 12
        let labelH: CGFloat = 26
        let headerH: CGFloat = 38
        let rows = Int(ceil(Double(tiles.count) / Double(cols)))
        let cw = CGFloat(cols) * tileW + CGFloat(cols + 1) * pad
        let ch = headerH + CGFloat(rows) * (tileH + labelH) + CGFloat(rows + 1) * pad

        let fmt = UIGraphicsImageRendererFormat()
        fmt.scale = 1.0
        fmt.opaque = true
        return UIGraphicsImageRenderer(size: CGSize(width: cw, height: ch), format: fmt).image { ctx in
            ctx.cgContext.interpolationQuality = .high
            UIColor(red: 0.063, green: 0.071, blue: 0.086, alpha: 1).setFill()
            ctx.fill(CGRect(x: 0, y: 0, width: cw, height: ch))

            let header = "Impromptu iOS Visual Matrix — \(mode.id) · \(Int(mode.width))x\(Int(mode.height)) · iOS \(UIDevice.current.systemVersion) (\(tiles.count) views)"
            (header as NSString).draw(
                at: CGPoint(x: pad, y: 10),
                withAttributes: [
                    .font: UIFont.monospacedSystemFont(ofSize: 15, weight: .semibold),
                    .foregroundColor: UIColor(red: 0.90, green: 0.92, blue: 0.94, alpha: 1),
                ]
            )

            for (idx, tile) in tiles.enumerated() {
                let r = idx / cols
                let c = idx % cols
                let x = pad + CGFloat(c) * (tileW + pad)
                let y = headerH + pad + CGFloat(r) * (tileH + labelH + pad)

                let barColor = tile.passed
                    ? UIColor(red: 0.11, green: 0.13, blue: 0.16, alpha: 1)
                    : UIColor(red: 0.23, green: 0.10, blue: 0.11, alpha: 1)
                barColor.setFill()
                ctx.fill(CGRect(x: x, y: y, width: tileW, height: labelH))

                let badge = tile.passed ? "OK" : "FAIL"
                let badgeColor = tile.passed
                    ? UIColor(red: 0.55, green: 0.84, blue: 0.64, alpha: 1)
                    : UIColor(red: 0.95, green: 0.55, blue: 0.51, alpha: 1)
                (badge as NSString).draw(
                    at: CGPoint(x: x + 8, y: y + 6),
                    withAttributes: [
                        .font: UIFont.monospacedSystemFont(ofSize: 11, weight: .semibold),
                        .foregroundColor: badgeColor,
                    ]
                )
                let title = "\(tile.viewId) (\(tile.page))"
                (title as NSString).draw(
                    in: CGRect(x: x + (tile.passed ? 32 : 44), y: y + 5, width: tileW - 52, height: labelH - 6),
                    withAttributes: [
                        .font: UIFont.monospacedSystemFont(ofSize: 12, weight: .medium),
                        .foregroundColor: UIColor(red: 0.90, green: 0.92, blue: 0.94, alpha: 1),
                    ]
                )

                tile.image.draw(in: CGRect(x: x, y: y + labelH, width: tileW, height: tileH))

                let borderColor = tile.passed
                    ? UIColor(red: 0.18, green: 0.20, blue: 0.25, alpha: 1)
                    : UIColor(red: 0.88, green: 0.42, blue: 0.46, alpha: 1)
                borderColor.setStroke()
                ctx.cgContext.setLineWidth(1)
                ctx.cgContext.stroke(CGRect(x: x + 0.5, y: y + 0.5, width: tileW - 1, height: tileH + labelH - 1))
            }
        }
    }

    private func emitArtifact(data: Data, filename: String, uti: String, outDir: URL?) throws {
        if let outDir {
            try data.write(to: outDir.appendingPathComponent(filename), options: .atomic)
        }
        let attachment = XCTAttachment(data: data, uniformTypeIdentifier: uti)
        attachment.name = filename
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    private static func resolveOutputDirectory() -> URL? {
        let env = ProcessInfo.processInfo.environment
        if let explicit = env["IMP_IOS_VISUAL_OUT"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           !explicit.isEmpty {
            return URL(fileURLWithPath: explicit, isDirectory: true)
        }
        if let undeclared = env["TEST_UNDECLARED_OUTPUTS_DIR"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           !undeclared.isEmpty {
            return URL(fileURLWithPath: undeclared, isDirectory: true)
                .appendingPathComponent("ios-visual-matrix", isDirectory: true)
        }
        return nil
    }

    private static func sha256Hex(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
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

    private static func makeDeterministicClockScript(
        seedSource: String,
        epochMs: Int64,
        timeZone: String,
        locale: String
    ) throws -> String {
        let startTag = "// BEGIN_VISUAL_MATRIX_CLOCK_SHIM"
        let endTag = "// END_VISUAL_MATRIX_CLOCK_SHIM"
        let startRange = try XCTUnwrap(
            seedSource.range(of: startTag),
            "Missing \(startTag) in visual_matrix_seed.mjs"
        )
        let endRange = try XCTUnwrap(
            seedSource.range(of: endTag, range: startRange.upperBound..<seedSource.endIndex),
            "Missing \(endTag) in visual_matrix_seed.mjs"
        )
        let fnBody = String(seedSource[startRange.upperBound..<endRange.lowerBound])
            .trimmingCharacters(in: .whitespacesAndNewlines)
        XCTAssertFalse(fnBody.isEmpty, "Empty clock shim in visual_matrix_seed.mjs")
        let enc = JSONEncoder()
        let tzJSON = String(decoding: try enc.encode(timeZone), as: UTF8.self)
        let localeJSON = String(decoding: try enc.encode(locale), as: UTF8.self)
        return "(\(fnBody))(\(epochMs), \(tzJSON), \(localeJSON));"
    }

    private static func makeHTML(origin: String, assetHash: String, mvpJSON: String) -> String {
        let wbCSS = ["shell", "topbar", "bottombar", "omnibox", "settings", "feedback"]
            .map { "<link rel=\"stylesheet\" href=\"/plugin-assets/workbench/\(assetHash)/ui/\($0).css\">" }
            .joined(separator: "\n  ")
        return """
        <!doctype html>
        <html lang="en" dir="ltr" data-theme="default" data-scheme="dark" style="color-scheme: dark;">
        <head>
          <meta charset="utf-8">
          <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
          <meta name="imp-ui-build-id" content="\(assetHash)">
          <meta name="imp-asset-manifest" content="\(assetHash)">
          <meta name="imp-instance-id" content="ios-visual-matrix">
          <meta name="imp-user-name" content="tester">
          <meta name="imp-viewer-principal" content="human:tester">
          <meta name="imp-feedback-enabled" content="1">
          <title>Impromptu iOS Visual Matrix</title>
          <link rel="stylesheet" href="/assets/\(assetHash)/ui/bundle.css" data-imp-ui-bundle="1">
          \(wbCSS)
          <script type="importmap">{"imports":{"@imp/theme":"/assets/\(assetHash)/ui/theme/index.js","@imp/theme/":"/assets/\(assetHash)/ui/theme/","@imp/core/":"/assets/\(assetHash)/ui/core/","@imp/components/":"/assets/\(assetHash)/ui/components/"}}</script>
          <script type="application/json" id="imp-mvp-plugins">\(mvpJSON)</script>
          <script>
            window.__errs = [];
            window.__unmapped = [];
            window.__matrixScheme = 'dark';
            window.__matrixReady = false;
            window.addEventListener('error', (e) => {
              const msg = String(e.message || (e.target && (e.target.src || e.target.href)) || e);
              if (!window.__errs.includes(msg)) window.__errs.push(msg);
            }, true);
            window.addEventListener('unhandledrejection', (e) => {
              const msg = 'rej:' + String(e.reason);
              if (!window.__errs.includes(msg)) window.__errs.push(msg);
            });
            const origConsoleError = console.error.bind(console);
            console.error = (...args) => {
              const msg = 'console:' + args.map((a) => String(a)).join(' ');
              if (!window.__errs.includes(msg)) window.__errs.push(msg);
              origConsoleError(...args);
            };
            const vvState = { width: 402, height: 874, offsetTop: 0, offsetLeft: 0, scale: 1 };
            const vvTarget = new EventTarget();
            Object.defineProperties(vvTarget, {
              width: { get: () => vvState.width },
              height: { get: () => vvState.height },
              offsetTop: { get: () => vvState.offsetTop },
              offsetLeft: { get: () => vvState.offsetLeft },
              pageTop: { get: () => vvState.offsetTop + window.scrollY },
              pageLeft: { get: () => vvState.offsetLeft + window.scrollX },
              scale: { get: () => vvState.scale },
            });
            window.__vvState = vvState;
            window.__vvTarget = vvTarget;
            Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => vvTarget });
            try { Object.defineProperty(window, 'SharedWorker', { configurable: true, value: undefined }); } catch {}
            window.EventSource = class extends EventTarget {
              constructor(url) {
                super();
                this.url = String(url || '');
                this.readyState = 0;
                this.onopen = null;
                this.onerror = null;
                this.onmessage = null;
                setTimeout(() => {
                  if (this.readyState === 2) return;
                  this.readyState = 1;
                  const openEv = new Event('open');
                  if (typeof this.onopen === 'function') this.onopen(openEv);
                  this.dispatchEvent(openEv);
                  try {
                    const p = new URL(this.url, location.origin).pathname
                      .replace(/^\\/stores\\/[a-z0-9][a-z0-9_-]{0,31}(?=\\/api\\/v1\\/)/, '');
                    if ((p === '/api/events' || p === '/api/v1/events') && window.__sseHello) {
                      this.dispatchEvent(new MessageEvent('hello', { data: JSON.stringify(window.__sseHello) }));
                    }
                  } catch {}
                }, 0);
              }
              close() { this.readyState = 2; }
            };
          </script>
        </head>
        <body>
          <div id="imp-root"></div>
          <script type="module">
            import {
              VISUAL_MATRIX_EPOCH_MS,
              VISUAL_MATRIX_TIMEZONE,
              VISUAL_MATRIX_LOCALE,
              createSeededApi,
              buildSeedDrafts,
              waitForVisualSettle,
              extractRenderedTimestamps,
            } from '/__test__/visual_matrix_seed.mjs';
            const now = VISUAL_MATRIX_EPOCH_MS;
            window.__matrixClockMeta = {
              epochMs: VISUAL_MATRIX_EPOCH_MS,
              timezone: VISUAL_MATRIX_TIMEZONE,
              locale: VISUAL_MATRIX_LOCALE,
            };
            window.__impMatrixSettle = waitForVisualSettle;
            window.__impMatrixTimestamps = extractRenderedTimestamps;
            window.__impMatrixInFlight = 0;
            const mf = JSON.parse(document.getElementById('imp-mvp-plugins').textContent);
            const api = createSeededApi({
              mvpManifest: mf,
              now,
              uiVersion: '\(assetHash)',
              instanceId: 'ios-visual-matrix',
              frameAssetBase: '\(origin)/assets/\(assetHash)/ui',
              frameComputerUiBase: '\(origin)/plugin-assets/computer/\(assetHash)/ui',
              frameUrlPrefix: '',
              getScheme: () => window.__matrixScheme || 'dark',
            });
            window.__sseHello = api.sseHello;
            const frameBridge = window.webkit?.messageHandlers?.\(frameHandlerName);
            if (frameBridge) {
              await frameBridge.postMessage({ previewSvg: api.previewSvg });
            }
            const enc = new TextEncoder();
            const origFetch = window.fetch.bind(window);
            const seededFetch = async (input, init) => {
              const raw = typeof input === 'string' ? input : (input instanceof URL ? input.href : (input && input.url) || '');
              const u = new URL(raw, location.origin);
              const p = u.pathname;
              const apiPath = p.replace(/^\\/stores\\/[a-z0-9][a-z0-9_-]{0,31}(?=\\/api\\/v1\\/)/, '');
              if (u.origin !== location.origin || !apiPath.startsWith('/api/')) {
                return origFetch(input, init);
              }
              const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
              if (api.isSsePath(p)) {
                const signal = (init && init.signal) || (input && input.signal);
                const stream = new ReadableStream({
                  start(ctrl) {
                    if (p === '/api/events' || apiPath === '/api/v1/events') {
                      ctrl.enqueue(enc.encode('event: hello\\ndata: ' + JSON.stringify(api.sseHello) + '\\n\\n'));
                    } else {
                      ctrl.enqueue(enc.encode(': ok\\n\\n'));
                    }
                    if (signal) signal.addEventListener('abort', () => { try { ctrl.close(); } catch {} }, { once: true });
                  },
                });
                return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream', 'cache-control': 'no-store' } });
              }
              let parsed = {};
              if (method !== 'GET' && method !== 'HEAD') {
                let rawBody = '';
                if (init && typeof init.body === 'string') rawBody = init.body;
                else if (init && init.body) { try { rawBody = await new Response(init.body).text(); } catch {} }
                else if (input instanceof Request) { try { rawBody = await input.clone().text(); } catch {} }
                if (rawBody) { try { parsed = JSON.parse(rawBody); } catch { parsed = {}; } }
              }
              const hit = api.handle(p, method, parsed, u.searchParams);
              if (!hit) {
                const key = method + ' ' + p;
                if (!window.__unmapped.includes(key)) window.__unmapped.push(key);
                return new Response(JSON.stringify({ error: 'unmapped API ' + key }), { status: 404, headers: { 'content-type': 'application/json' } });
              }
              if (p === '/api/frame' && method === 'POST' && frameBridge && hit.payload && hit.payload.cap) {
                const rec = api.frames.get(hit.payload.cap);
                if (rec) await frameBridge.postMessage({ cap: hit.payload.cap, html: rec.html });
              }
              const bodyText = typeof hit.payload === 'string' ? hit.payload : JSON.stringify(hit.payload);
              return new Response(bodyText, {
                status: hit.status,
                headers: {
                  'content-type': hit.contentType || 'application/json; charset=utf-8',
                  'cache-control': 'no-store',
                  ...(hit.headers || {}),
                },
              });
            };
            window.fetch = async (input, init) => {
              window.__impMatrixInFlight += 1;
              try {
                return await seededFetch(input, init);
              } finally {
                window.__impMatrixInFlight = Math.max(0, window.__impMatrixInFlight - 1);
              }
            };
            await import('/plugin-assets/workbench/\(assetHash)/ui/dist/boot.js');
            const end = performance.now() + 15000;
            while (performance.now() < end && !(window.__impWorkbench && window.__impWorkbench.pages?.peek?.().length > 0)) {
              await new Promise((r) => setTimeout(r, 30));
            }
            const wb = window.__impWorkbench;
            if (wb) {
              for (const d of buildSeedDrafts(now)) {
                wb.drafts?.set?.(d.key, {
                  text: d.text,
                  attachments: [],
                  selectionStart: 0,
                  selectionEnd: 0,
                  updatedMs: d.updatedMs,
                  origin: d.origin,
                });
              }
            }
            window.__matrixReady = true;
          </script>
        </body>
        </html>
        """
    }
}
