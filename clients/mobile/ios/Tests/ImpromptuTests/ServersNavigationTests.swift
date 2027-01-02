import Foundation
@testable import Impromptu
import ImpromptuIOSCore
import Network
import UIKit
import UIKit.UIGestureRecognizerSubclass
import WebKit
import XCTest

private final class RecordingImpHostHandler: NSObject, WKScriptMessageHandlerWithReply {
    private(set) var ops: [String] = []
    var onOpenSwitcher: (() -> Void)?

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        if let dict = message.body as? [String: Any], let op = dict["op"] as? String {
            ops.append(op)
            if op == "openInstanceSwitcher" {
                onOpenSwitcher?()
            }
            if op == "switcher.setFrame" {
                // Nothing here can place Zone A, so refuse and let Workbench open the full-screen switcher.
                replyHandler(["ok": false], nil)
                return
            }
        }
        replyHandler(["ok": true], nil)
    }
}

private final class RecordingZoneAHandler: NSObject, WKScriptMessageHandlerWithReply {
    struct OpenCall: Equatable {
        let pairingId: String
        let mode: String
    }

    var registry: [String: Any]
    var credentialPairingIds: [String]
    let handshake: [String: Any]
    private(set) var openCalls: [OpenCall] = []
    private(set) var probeCount = 0
    var onOpen: ((OpenCall) -> [String: Any])?

    init(registry: [String: Any], credentialPairingIds: [String], handshake: [String: Any]) {
        self.registry = registry
        self.credentialPairingIds = credentialPairingIds
        self.handshake = handshake
    }

    func resetCounters() {
        openCalls.removeAll()
        probeCount = 0
    }

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        let request: ZoneARequest
        do {
            let envelope = try BridgeEnvelope.parse(body: message.body, rejectTier1Keys: true)
            request = try ZoneARequest.decode(envelope)
        } catch let err as BridgeError {
            replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            return
        } catch {
            replyHandler(nil, BridgeError.encodeReplyError(code: "invalid_envelope", message: "\(error)"))
            return
        }
        switch request {
        case .registryLoad:
            replyHandler(["registry": registry, "credentialPairingIds": credentialPairingIds], nil)
        case let .registrySave(saved):
            if let obj = saved.toJSONValue().toFoundation() as? [String: Any] {
                registry = obj
            }
            replyHandler(["ok": true], nil)
        case let .serverProbe(baseURL, _):
            probeCount += 1
            replyHandler(["status": "ok", "baseUrl": baseURL, "handshake": handshake], nil)
        case let .instanceOpen(pairingId, mode, _):
            let call = OpenCall(pairingId: pairingId, mode: mode.rawValue)
            openCalls.append(call)
            let reply = onOpen?(call) ?? ["state": "opened_online", "registry": registry]
            replyHandler(reply, nil)
        case .uiBundleStatus:
            replyHandler([
                "activeSource": "bundled",
                "activeVersion": "bundled",
                "bundledVersion": "bundled",
                "pinnedToBundled": false,
            ], nil)
        default:
            replyHandler(["ok": true], nil)
        }
    }
}

private final class FailingListCredentialStore: CredentialStore, @unchecked Sendable {
    private let inner = InMemoryCredentialStore()
    private let lock = NSLock()
    private var shouldFailList = false

    func setFailList(_ fail: Bool) {
        lock.lock()
        shouldFailList = fail
        lock.unlock()
    }

    func load(pairingId: String) throws -> PairingCredentials? { try inner.load(pairingId: pairingId) }
    func save(_ credentials: PairingCredentials) throws { try inner.save(credentials) }
    func delete(pairingId: String) throws { try inner.delete(pairingId: pairingId) }
    func listPairingIds() throws -> [String] {
        lock.lock()
        let fail = shouldFailList
        lock.unlock()
        if fail {
            throw NSError(domain: NSOSStatusErrorDomain, code: -25308) // errSecInteractionNotAllowed
        }
        return try inner.listPairingIds()
    }
}

private final class StubEndedPanRecognizer: UIPanGestureRecognizer {
    private let stubState: UIGestureRecognizer.State
    private let stubTranslation: CGPoint
    private let stubVelocity: CGPoint

    init(state: UIGestureRecognizer.State, translation: CGPoint, velocity: CGPoint) {
        self.stubState = state
        self.stubTranslation = translation
        self.stubVelocity = velocity
        super.init(target: nil, action: nil)
    }

    override var state: UIGestureRecognizer.State {
        get { stubState }
        set {}
    }

    override func translation(in view: UIView?) -> CGPoint { stubTranslation }
    override func velocity(in view: UIView?) -> CGPoint { stubVelocity }
}

private final class ServersNavTracker: NSObject, WKNavigationDelegate, WKUIDelegate {
    private(set) var finished = false
    private(set) var failure: Error?
    private(set) var terminated = false
    private(set) var finishCount = 0

    func begin() {
        finished = false
        failure = nil
        terminated = false
    }

    var stateDescription: String {
        "finished=\(finished) finishCount=\(finishCount) terminated=\(terminated) failure=\(failure.map { String(describing: $0) } ?? "nil")"
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        finished = true
        finishCount += 1
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        failure = error
    }

    func webView(
        _ webView: WKWebView,
        didFailProvisionalNavigation navigation: WKNavigation!,
        withError error: Error
    ) {
        failure = error
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        terminated = true
    }
}

/// Minimal loopback static server serving bundled `ui-bundle/` assets and counting `GET /` loads
/// so warm-resume tests can verify zero reloads on a real `http://127.0.0.1:<port>` origin.
private final class ServersTestLoopbackServer: @unchecked Sendable {
    private let bundleRoot: URL
    private let assetHash: String
    private let seedJS: Data
    private let bundledCSS: Data
    private let queue = DispatchQueue(label: "imp.test.servers-nav.http", attributes: .concurrent)
    private let lock = NSLock()
    private var listener: NWListener?
    private var indexHTML = Data()
    private var indexLoads = 0
    private var missing: [String] = []

    init(bundleRoot: URL, assetHash: String, seedJS: Data) throws {
        self.bundleRoot = bundleRoot.resolvingSymlinksInPath()
        self.assetHash = assetHash
        self.seedJS = seedJS
        var css = Data()
        for rel in ["ui/dist/theme.css", "ui/theme/themes/warm-paper.css", "ui/theme/themes/terminal-one-dark.css", "ui/dist/boot.css"] {
            let url = self.bundleRoot.appendingPathComponent(rel)
            if let data = try? Data(contentsOf: url) {
                css.append(data)
                css.append(0x0A)
            }
        }
        let compDir = self.bundleRoot.appendingPathComponent("ui/components", isDirectory: true)
        let names = ((try? FileManager.default.contentsOfDirectory(atPath: compDir.path)) ?? [])
            .filter { $0.hasSuffix(".css") }
            .sorted()
        for name in names {
            css.append(try Data(contentsOf: compDir.appendingPathComponent(name)))
            css.append(0x0A)
        }
        self.bundledCSS = css
    }

    func setIndexHTML(_ html: String) {
        lock.lock()
        indexHTML = Data(html.utf8)
        lock.unlock()
    }

    var indexLoadCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return indexLoads
    }

    var missingPaths: [String] {
        lock.lock()
        defer { lock.unlock() }
        return missing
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
        return try await withCheckedThrowingContinuation { cont in
            let once = NSLock()
            var done = false
            let finish: (Result<UInt16, Error>) -> Void = { res in
                once.lock()
                let should = !done
                done = true
                once.unlock()
                if should { cont.resume(with: res) }
            }
            lst.stateUpdateHandler = { state in
                switch state {
                case .ready:
                    if let port = lst.port?.rawValue {
                        finish(.success(port))
                    } else {
                        finish(.failure(NSError(domain: "ServersTestLoopbackServer", code: 1)))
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
            guard let self, err == nil else { conn.cancel(); return }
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
        let first = header.split(separator: "\r\n", maxSplits: 1).first.map(String.init) ?? ""
        let parts = first.split(separator: " ")
        guard parts.count >= 2 else { send(400, "Bad Request", "text/plain", Data(), false, conn); return }
        let method = String(parts[0]).uppercased()
        let rawPath = String(parts[1]).split(separator: "?", maxSplits: 1).first.map(String.init) ?? "/"
        let path = rawPath.removingPercentEncoding ?? rawPath
        let headOnly = method == "HEAD"
        if path == "/" || path == "/index.html" || path == "/shell.html" {
            lock.lock()
            if !headOnly { indexLoads += 1 }
            let html = indexHTML
            lock.unlock()
            send(200, "OK", "text/html; charset=utf-8", html, headOnly, conn)
            return
        }
        if path == "/favicon.ico" {
            send(204, "No Content", "text/plain", Data(), true, conn)
            return
        }
        if path == "/sw.js" {
            send(200, "OK", "text/javascript; charset=utf-8", Data("// noop\n".utf8), headOnly, conn)
            return
        }
        if path == "/config.json" {
            send(200, "OK", "application/json; charset=utf-8", Data("{\"stores\":[]}".utf8), headOnly, conn)
            return
        }
        if path == "/__test__/visual_matrix_seed.mjs" {
            send(200, "OK", "text/javascript; charset=utf-8", seedJS, headOnly, conn)
            return
        }
        let uiPrefix = "/assets/\(assetHash)/ui/"
        if path.hasPrefix(uiPrefix) {
            let rel = String(path.dropFirst(uiPrefix.count))
            if rel == "bundle.css" {
                send(200, "OK", "text/css; charset=utf-8", bundledCSS, headOnly, conn)
                return
            }
            if (rel == "theme.css" || rel == "boot.css" || rel == "boot.js"),
               let url = resolve("ui/dist/\(rel)"),
               let data = try? Data(contentsOf: url) {
                send(200, "OK", Self.mime(url.pathExtension), data, headOnly, conn)
                return
            }
            if let url = resolve("ui/\(rel)"), let data = try? Data(contentsOf: url) {
                send(200, "OK", Self.mime(url.pathExtension), data, headOnly, conn)
                return
            }
        }
        if path.hasPrefix("/plugin-assets/") {
            let segs = String(path.dropFirst("/plugin-assets/".count))
                .split(separator: "/", maxSplits: 2, omittingEmptySubsequences: false)
            if segs.count == 3, String(segs[1]) == assetHash,
               let url = resolve("plugins/\(segs[0])/\(segs[2])"),
               let data = try? Data(contentsOf: url) {
                send(200, "OK", Self.mime(url.pathExtension), data, headOnly, conn)
                return
            }
        }
        lock.lock()
        if missing.count < 32, !missing.contains(path) {
            missing.append(path)
        }
        lock.unlock()
        send(404, "Not Found", "application/json", Data("{\"error\":\"not found\"}".utf8), headOnly, conn)
    }

    private func resolve(_ rel: String) -> URL? {
        guard !rel.isEmpty, !rel.contains("..") else { return nil }
        var cands: [String] = []
        if rel.hasSuffix(".js") {
            for prefix in ["ui/components/", "ui/core/", "ui/theme/"] where rel.hasPrefix(prefix) {
                let tail = String(rel.dropFirst(prefix.count))
                if let slash = tail.lastIndex(of: "/") {
                    cands.append("\(prefix)\(tail[..<slash])/dist/\(tail[tail.index(after: slash)...])")
                }
                cands.append("\(prefix)dist/\(tail)")
            }
        }
        cands.append(rel)
        let rootPrefix = bundleRoot.path.hasSuffix("/") ? bundleRoot.path : bundleRoot.path + "/"
        for cand in cands {
            let url = bundleRoot.appendingPathComponent(cand).resolvingSymlinksInPath()
            var isDir: ObjCBool = false
            if url.path.hasPrefix(rootPrefix), FileManager.default.fileExists(atPath: url.path, isDirectory: &isDir), !isDir.boolValue {
                return url
            }
        }
        return nil
    }

    private func send(_ status: Int, _ reason: String, _ mime: String, _ body: Data, _ headOnly: Bool, _ conn: NWConnection) {
        let hdr = [
            "HTTP/1.1 \(status) \(reason)",
            "Content-Type: \(mime)",
            "Content-Length: \(body.count)",
            "Cache-Control: no-store",
            "Access-Control-Allow-Origin: *",
            "Connection: close",
            "",
            "",
        ].joined(separator: "\r\n")
        var payload = Data(hdr.utf8)
        if !headOnly { payload.append(body) }
        conn.send(content: payload, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in
            conn.cancel()
        })
    }

    private static func mime(_ ext: String) -> String {
        switch ext.lowercased() {
        case "css": return "text/css; charset=utf-8"
        case "js", "mjs": return "text/javascript; charset=utf-8"
        case "json": return "application/json; charset=utf-8"
        case "svg": return "image/svg+xml"
        case "png": return "image/png"
        case "woff2": return "font/woff2"
        default: return "application/octet-stream"
        }
    }
}

/// Real iOS Simulator regression tests verifying:
/// 1. Zone B top bar has no dedicated Servers button next to Refresh.
/// 2. `Servers` appears as a regular navigable view in the Views/navigation menu on iOS hosts.
/// 3. Zone A `Servers` renders a clear, working Back button (omitted on 0-server onboarding),
///    and Back, active-server tap, and Escape return cleanly to the active workspace without reload.
@MainActor
final class ServersNavigationTests: XCTestCase {
    private static let pairA = "11111111-1111-4111-8111-111111111111"
    private static let pairB = "22222222-2222-4222-9222-222222222222"
    private static let instA = "inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2"
    private static let instB = "inst_1a2b3c4d5e6f708192a3b4c5d6e7f809"
    private static var retainedWindows: [UIWindow] = []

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
            .appendingPathComponent("ios-servers-nav", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func capturePNG(_ wv: WKWebView, name: String) async throws {
        let cfg = WKSnapshotConfiguration()
        cfg.rect = CGRect(x: 0, y: 0, width: 402, height: 874)
        cfg.snapshotWidth = NSNumber(value: 402)
        cfg.afterScreenUpdates = true
        let image = try await wv.takeSnapshot(configuration: cfg)
        let data = try XCTUnwrap(image.pngData(), "PNG encode failed for \(name)")
        if let dir = outputDirectory() {
            try data.write(to: dir.appendingPathComponent(name), options: .atomic)
        }
        let att = XCTAttachment(data: data, uniformTypeIdentifier: "public.png")
        att.name = name
        att.lifetime = .keepAlways
        add(att)
    }

    private final class EvalOnceBox: @unchecked Sendable {
        private let lock = NSLock()
        private var done = false
        func claim() -> Bool {
            lock.lock()
            defer { lock.unlock() }
            guard !done else { return false }
            done = true
            return true
        }
    }

    private func evalJSBounded<T: Sendable>(
        _ wv: WKWebView,
        _ expr: String,
        timeout: TimeInterval = 10,
        as type: T.Type
    ) async -> T? {
        await withCheckedContinuation { (cont: CheckedContinuation<T?, Never>) in
            let once = EvalOnceBox()
            let nanos = UInt64(max(0.1, timeout) * 1_000_000_000)
            let timer = Task { @MainActor in
                try? await Task.sleep(nanoseconds: nanos)
                if once.claim() { cont.resume(returning: nil) }
            }
            wv.evaluateJavaScript(expr) { value, _ in
                timer.cancel()
                let typed = value as? T
                if once.claim() { cont.resume(returning: typed) }
            }
        }
    }

    private func waitForJS(
        _ wv: WKWebView,
        _ expr: String,
        timeout: TimeInterval = 20,
        nav: ServersNavTracker? = nil
    ) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let nav {
                if nav.failure != nil || nav.terminated {
                    return false
                }
                if !nav.finished {
                    try? await Task.sleep(nanoseconds: 80_000_000)
                    continue
                }
            }
            let remaining = deadline.timeIntervalSinceNow
            guard remaining > 0 else { break }
            if await evalJSBounded(wv, expr, timeout: min(10, remaining), as: Bool.self) == true {
                return true
            }
            try? await Task.sleep(nanoseconds: 80_000_000)
        }
        return false
    }

    private func makeSampleHandshake(uiVersion: String = "7c3a91e4f0b28d11") -> [String: Any] {
        [
            "service": "impromptu",
            "instance_id": Self.instA,
            "display_name": "Home Lab",
            "protocol_version": 1,
            "min_protocol_version": 1,
            "ui_version": uiVersion,
            "asset_manifest_hash": "4e8b12c9a03f7715",
            "schema_version": 1,
            "min_client_schema": 1,
            "base_path": "",
            "auth_modes": ["device_pair", "bearer_token", "cookie"],
            "capabilities": ["sse.cursor_vector", "auth.device_tokens", "push.relay_e2ee_v1"],
            "limits": ["max_blob_bytes": 2_097_152, "sse_max_gap": 2_000],
            "push": ["enabled": true, "modes": ["e2ee"], "webpush_vapid_pubkey": NSNull()],
            "oidc": NSNull(),
        ]
    }

    private func makeSampleRegistry(nowMs: Int64, autoOpen: Bool) -> [String: Any] {
        [
            "v": 1,
            "active_pairing_id": Self.pairA,
            "instances": [
                [
                    "pairing_id": Self.pairA,
                    "instance_id": Self.instA,
                    "base_url": "https://home.example.ts.net",
                    "display_name": "Home Lab",
                    "alias": NSNull(),
                    "last_connected_at": nowMs - 120_000,
                    "last_active_at": nowMs - 30_000,
                    "handshake": [
                        "protocol_version": 1,
                        "min_protocol_version": 1,
                        "ui_version": "7c3a91e4f0b28d11",
                        "auth_modes": ["device_pair"],
                        "capabilities": ["push.relay_e2ee_v1"],
                    ],
                    "push": ["enabled": true, "mode": "e2ee", "relay_url": NSNull(), "route_id": NSNull(), "expires_at": NSNull()],
                    "offline_shell": NSNull(),
                    "queued_outbox_count": 0,
                    "unread_count": 0,
                ],
                [
                    "pairing_id": Self.pairB,
                    "instance_id": Self.instB,
                    "base_url": "https://studio.example.ts.net",
                    "display_name": "Studio",
                    "alias": NSNull(),
                    "last_connected_at": nowMs - 3_600_000,
                    "last_active_at": nowMs - 3_600_000,
                    "handshake": [
                        "protocol_version": 1,
                        "min_protocol_version": 1,
                        "ui_version": "7c3a91e4f0b28d11",
                        "auth_modes": ["device_pair"],
                        "capabilities": [],
                    ],
                    "push": ["enabled": false, "mode": NSNull(), "relay_url": NSNull(), "route_id": NSNull(), "expires_at": NSNull()],
                    "offline_shell": NSNull(),
                    "queued_outbox_count": 0,
                    "unread_count": 2,
                ],
            ],
            "prefs": ["theme": "dark", "biometric_lock": false, "auto_open_last_instance": autoOpen],
        ]
    }

    private func makeZoneBHTML(origin: String, assetHash: String, mvpJSON: String) -> String {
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
          <meta name="imp-instance-id" content="ios-servers-nav">
          <meta name="imp-user-name" content="tester">
          <meta name="imp-viewer-principal" content="human:tester">
          <meta name="imp-feedback-enabled" content="1">
          <title>Impromptu</title>
          <link rel="stylesheet" href="/assets/\(assetHash)/ui/bundle.css" data-imp-ui-bundle="1">
          \(wbCSS)
          <script type="importmap">{"imports":{"@imp/theme":"/assets/\(assetHash)/ui/theme/index.js","@imp/theme/":"/assets/\(assetHash)/ui/theme/","@imp/core/":"/assets/\(assetHash)/ui/core/","@imp/components/":"/assets/\(assetHash)/ui/components/"}}</script>
          <script type="application/json" id="imp-mvp-plugins">\(mvpJSON)</script>
          <script>
            window.__errs = [];
            window.__ready = false;
            window.addEventListener('error', (e) => window.__errs.push(String(e.message || e)), true);
            window.addEventListener('unhandledrejection', (e) => window.__errs.push('rej:' + String(e.reason)));
            try { Object.defineProperty(window, 'SharedWorker', { configurable: true, value: undefined }); } catch {}
            window.EventSource = class extends EventTarget {
              constructor(url) {
                super(); this.url = String(url || ''); this.readyState = 1;
                setTimeout(() => {
                  this.dispatchEvent(new Event('open'));
                  if (window.__sseHello) this.dispatchEvent(new MessageEvent('hello', { data: JSON.stringify(window.__sseHello) }));
                }, 0);
              }
              close() { this.readyState = 2; }
            };
          </script>
        </head>
        <body>
          <div id="imp-root"></div>
          <script type="module">
            import { VISUAL_MATRIX_EPOCH_MS, createSeededApi, waitForVisualSettle } from '/__test__/visual_matrix_seed.mjs';
            const mf = JSON.parse(document.getElementById('imp-mvp-plugins').textContent);
            const api = createSeededApi({
              mvpManifest: mf, now: VISUAL_MATRIX_EPOCH_MS, uiVersion: '\(assetHash)',
              instanceId: 'ios-servers-nav', frameAssetBase: '\(origin)/assets/\(assetHash)/ui',
              frameComputerUiBase: '\(origin)/plugin-assets/computer/\(assetHash)/ui',
              frameUrlPrefix: '', getScheme: () => 'dark',
            });
            window.__sseHello = api.sseHello;
            window.__settle = waitForVisualSettle;
            const origFetch = window.fetch.bind(window);
            const enc = new TextEncoder();
            window.fetch = async (input, init) => {
              const raw = typeof input === 'string' ? input : (input instanceof URL ? input.href : (input && input.url) || '');
              const u = new URL(raw, location.origin);
              const p = u.pathname;
              const apiPath = p.replace(/^\\/stores\\/[a-z0-9][a-z0-9_-]{0,31}(?=\\/api\\/v1\\/)/, '');
              if (u.origin !== location.origin || !apiPath.startsWith('/api/')) return origFetch(input, init);
              if (api.isSsePath(p)) {
                const stream = new ReadableStream({
                  start(ctrl) {
                    ctrl.enqueue(enc.encode('event: hello\\ndata: ' + JSON.stringify(api.sseHello) + '\\n\\n'));
                    init?.signal?.addEventListener('abort', () => { try { ctrl.close(); } catch {} }, { once: true });
                  },
                });
                return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
              }
              const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
              let parsed = {};
              if (method !== 'GET' && method !== 'HEAD' && init && typeof init.body === 'string') {
                try { parsed = JSON.parse(init.body); } catch {}
              }
              const hit = api.handle(p, method, parsed, u.searchParams);
              if (!hit) return new Response('{}', { status: 404, headers: { 'content-type': 'application/json' } });
              const body = typeof hit.payload === 'string' ? hit.payload : JSON.stringify(hit.payload);
              return new Response(body, { status: hit.status, headers: { 'content-type': hit.contentType || 'application/json', ...(hit.headers || {}) } });
            };
            await import('/plugin-assets/workbench/\(assetHash)/ui/dist/boot.js');
            const end = performance.now() + 15000;
            while (performance.now() < end && !(window.__impWorkbench && window.__impWorkbench.pages?.peek?.().length > 0)) {
              await new Promise((r) => setTimeout(r, 30));
            }
            window.__ready = true;
          </script>
        </body>
        </html>
        """
    }

    func testZoneBTopbarOmitsServersAndViewsMenuOpensZoneAServersWithBack() async throws {
        let testBundle = Bundle(for: Self.self)
        let seedURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_seed", withExtension: "mjs"))
        let pluginsURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_plugins", withExtension: "json"))
        let bundleRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        let wwwRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("www", isDirectory: true))
        XCTAssertTrue(
            FileManager.default.fileExists(atPath: wwwRoot.appendingPathComponent("index.html").path),
            "Missing bundled Zone A www/index.html at \(wwwRoot.path)"
        )

        let assetMf = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: bundleRoot.appendingPathComponent("ui/dist/asset_manifest.json"))) as? [String: Any]
        )
        let assetHash = try XCTUnwrap(assetMf["asset_manifest_hash"] as? String)
        let rawPlugins = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: pluginsURL)) as? [[String: Any]])
        let enabled = rawPlugins.compactMap { $0["manifestEntry"] as? [String: Any] }
        let mvp: [String: Any] = [
            "ok": true, "ui_version": assetHash, "asset_manifest_hash": assetHash,
            "shell_url": "/shell.html", "user_name": "tester", "viewer_principal": "human:tester",
            "auth_required": false, "feedback_destination": true, "disabled": [], "enabled": enabled,
        ]
        let mvpJSON = String(decoding: try JSONSerialization.data(withJSONObject: mvp, options: [.sortedKeys]), as: UTF8.self)
            .replacingOccurrences(of: "<", with: "\\u003c")

        let server = try ServersTestLoopbackServer(bundleRoot: bundleRoot, assetHash: assetHash, seedJS: Data(contentsOf: seedURL))
        let port = try await server.start()
        defer { server.stop() }
        let origin = "http://127.0.0.1:\(port)"
        server.setIndexHTML(makeZoneBHTML(origin: origin, assetHash: assetHash, mvpJSON: mvpJSON))

        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let window = UIWindow(windowScene: scene)
        window.overrideUserInterfaceStyle = .dark
        let vc = UIViewController()
        vc.view.backgroundColor = .black
        window.rootViewController = vc
        window.makeKeyAndVisible()
        vc.view.layoutIfNeeded()
        if vc.view.safeAreaInsets.top == 0 {
            vc.additionalSafeAreaInsets = UIEdgeInsets(top: 59, left: 0, bottom: 34, right: 0)
            vc.view.layoutIfNeeded()
        }
        Self.retainedWindows.append(window)

        // Mount Zone A (real bundled capacitor://localhost/index.html) underneath Zone B.
        let nowMs = EpochClock.nowMs()
        let zoneAHandler = RecordingZoneAHandler(
            registry: makeSampleRegistry(nowMs: nowMs, autoOpen: true),
            credentialPairingIds: [Self.pairA, Self.pairB],
            handshake: makeSampleHandshake()
        )
        let zaUCC = WKUserContentController()
        zaUCC.addScriptMessageHandler(zoneAHandler, contentWorld: .page, name: ImpromptuConstants.zoneAHandlerName)
        zaUCC.addUserScript(WKUserScript(
            source: NativeIntakeScripts.makeZoneABootstrapScript(),
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))
        zaUCC.addUserScript(WKUserScript(
            source: "window.__zaErrs = []; window.addEventListener('error', (e) => window.__zaErrs.push(String(e.message || e)), true); window.addEventListener('unhandledrejection', (e) => window.__zaErrs.push('rej:' + String(e.reason)));",
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))
        let zaCfg = WebViewShell.makeConfiguration(dataStore: .nonPersistent(), userContentController: zaUCC)
        zaCfg.setURLSchemeHandler(ZoneASchemeHandler(wwwRoot: wwwRoot), forURLScheme: ImpromptuConstants.zoneAScheme)
        let zaNav = ServersNavTracker()
        let zaPinner = PinnedWebViewScrollDelegate()
        let zaWV = WebViewShell.makeWebView(
            configuration: zaCfg,
            surfaceColor: .black,
            navigationDelegate: zaNav,
            uiDelegate: zaNav,
            scrollPinner: zaPinner
        )
        zaWV.translatesAutoresizingMaskIntoConstraints = true
        zaWV.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        vc.view.addSubview(zaWV)

        // Mount Zone B (real bundled Workbench with ImpHost switcher.v1) on top.
        let paired = try NormalizedServerURL.parse(origin, requireExplicitScheme: true)
        let zbHandler = RecordingImpHostHandler()
        let zbUCC = WKUserContentController()
        zbUCC.addScriptMessageHandler(zbHandler, contentWorld: .page, name: ImpromptuConstants.impHostHandlerName)
        let bootstrap = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "__imp_servers_nav_ev",
            eventToken: "imp_servers_nav_tok",
            enableOfflineBootGuard: false
        )
        zbUCC.addUserScript(WKUserScript(source: bootstrap, injectionTime: .atDocumentStart, forMainFrameOnly: true))
        let zbCfg = WebViewShell.makeConfiguration(dataStore: .nonPersistent(), userContentController: zbUCC)
        let zbNav = ServersNavTracker()
        let zbPinner = PinnedWebViewScrollDelegate()
        let zbWV = WebViewShell.makeWebView(
            configuration: zbCfg,
            surfaceColor: .black,
            navigationDelegate: zbNav,
            uiDelegate: zbNav,
            scrollPinner: zbPinner
        )
        zbWV.translatesAutoresizingMaskIntoConstraints = true
        zbWV.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        vc.view.addSubview(zbWV)

        defer {
            WebViewShell.teardown(zbWV, handlerNames: [ImpromptuConstants.impHostHandlerName], scrollPinner: zbPinner)
            WebViewShell.teardown(zaWV, handlerNames: [ImpromptuConstants.zoneAHandlerName], scrollPinner: zaPinner)
            window.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        zbHandler.onOpenSwitcher = { zbWV.isHidden = true }
        zoneAHandler.onOpen = { _ in
            zbWV.isHidden = false
            return ["state": "opened_online", "registry": zoneAHandler.registry]
        }

        zaNav.begin()
        zbNav.begin()
        zaWV.load(URLRequest(url: try XCTUnwrap(URL(string: "capacitor://localhost/index.html"))))
        zbWV.load(URLRequest(url: try XCTUnwrap(URL(string: "\(origin)/"))))

        let zbBooted = await waitForJS(
            zbWV,
            "Boolean(window.__ready && document.querySelector('.imp-wb-topbar [data-action=\"reload-ui\"] svg') && document.querySelector('#imp-wb-feedback-btn svg.imp-wb-fb-bug-svg'))",
            timeout: 60,
            nav: zbNav
        )
        let zbErrs = await evalJSBounded(zbWV, "JSON.stringify(window.__errs || [])", timeout: 5, as: String.self) ?? "<timeout>"
        XCTAssertTrue(zbBooted, "Zone B failed to boot: nav=\(zbNav.stateDescription) errs=\(zbErrs) missing=\(server.missingPaths)")
        guard zbBooted else { return }

        _ = try? await zbWV.callAsyncJavaScript("""
        if (window.__settle) await window.__settle(document.body, { includeBody: true, animTimeoutMs: 500 });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        """, arguments: [:], in: nil, contentWorld: .page)
        try await Task.sleep(nanoseconds: 600_000_000)

        // 1. Capture Zone B top bar & inspect actions next to Refresh.
        try await capturePNG(zbWV, name: "01-zone-b-topbar.png")
        let topbarVal = try await zbWV.evaluateJavaScript("""
        JSON.stringify({
          hasSwitcherBtn: Boolean(document.querySelector('.imp-wb-topbar [data-action="open-instance-switcher"], .imp-wb-switcher-btn')),
          hasReloadBtn: Boolean(document.querySelector('.imp-wb-topbar [data-action="reload-ui"]')),
          hasFeedbackBtn: Boolean(document.querySelector('.imp-wb-topbar [data-action="open-feedback"]')),
          hasSwitcherCap: Boolean(window.ImpHost && window.ImpHost.capabilities && (typeof window.ImpHost.capabilities.has === 'function' ? window.ImpHost.capabilities.has('switcher.v1') : window.ImpHost.capabilities.includes('switcher.v1'))),
          view: window.__impWorkbench.inspect().view,
          pagesIncludeServers: window.__impWorkbench.pages.peek().some((p) => p.id === 'servers'),
        })
        """)
        let topbarRaw = try XCTUnwrap(topbarVal as? String)
        let topbar = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(topbarRaw.utf8)) as? [String: Any])
        XCTAssertEqual(topbar["hasSwitcherCap"] as? Bool, true)
        XCTAssertEqual(topbar["hasReloadBtn"] as? Bool, true, "Refresh button must remain in top bar")
        XCTAssertEqual(topbar["hasFeedbackBtn"] as? Bool, true, "Feedback button must remain in top bar")
        XCTAssertEqual(topbar["hasSwitcherBtn"] as? Bool, false, "Top bar must NOT have a dedicated Servers button next to Refresh")
        XCTAssertEqual(topbar["pagesIncludeServers"] as? Bool, false, "wb.pages must stay aligned with discovered [[ui.pages]]")

        // Stamp live workspace state to verify switching to Servers and returning preserves it.
        let initialView = (topbar["view"] as? String) ?? ""
        _ = try await zbWV.evaluateJavaScript("window.__warmSentinel = 'keep-me-7874'; true")

        // 2. Open the Views / Navigation switcher menu and capture screenshot.
        _ = try await zbWV.evaluateJavaScript("document.querySelector('#imp-wb-nav-customize')?.click(); true")
        let menuOpen = await waitForJS(zbWV, "Boolean(document.querySelector('[data-part=\"nav-customize-overlay\"][open], [data-part=\"nav-more-overlay\"][open]'))", timeout: 10)
        XCTAssertTrue(menuOpen, "Views/navigation switcher sheet did not open")
        _ = try await zbWV.evaluateJavaScript("""
        (() => {
          const row = document.querySelector('[data-page-id="servers"]');
          const panel = row?.closest('.imp-wb-nav-panel');
          if (row) row.scrollIntoView({ block: 'center' });
          let sc = panel?.parentElement;
          while (sc && sc !== document.body) {
            if (sc.scrollHeight > sc.clientHeight + 2) { sc.scrollTop = sc.scrollHeight; break; }
            sc = sc.parentElement;
          }
          return true;
        })()
        """)
        try await Task.sleep(nanoseconds: 350_000_000)
        try await capturePNG(zbWV, name: "02-zone-b-views-menu.png")

        let menuVal = try await zbWV.evaluateJavaScript("""
        JSON.stringify({
          hasServers: Boolean(document.querySelector('[data-part="nav-customize-available"] [data-page-id="servers"], [data-part="nav-more-available"] [data-page-id="servers"]')),
          title: document.querySelector('[data-page-id="servers"] imp-row[data-action="nav-open"]')?.title || '',
          hasPin: Boolean(document.querySelector('[data-page-id="servers"] [data-action="nav-pin"]')),
          availableIds: [...document.querySelectorAll('[data-part="nav-customize-available"] [data-page-id], [data-part="nav-more-available"] [data-page-id]')].map((el) => el.dataset.pageId),
        })
        """)
        let menuRaw = try XCTUnwrap(menuVal as? String)
        let menu = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(menuRaw.utf8)) as? [String: Any])
        XCTAssertEqual(menu["hasServers"] as? Bool, true, "Views/navigation menu must list Servers (got \(menuRaw))")
        XCTAssertEqual(menu["title"] as? String, "Servers")
        if menu["hasServers"] as? Bool == true {
            _ = try await zbWV.evaluateJavaScript("document.querySelector('[data-page-id=\"servers\"] imp-row[data-action=\"nav-open\"]')?.click(); true")
            let deadline = Date().addingTimeInterval(5)
            while Date() < deadline && !zbHandler.ops.contains("openInstanceSwitcher") {
                try await Task.sleep(nanoseconds: 50_000_000)
            }
            XCTAssertTrue(zbHandler.ops.contains("openInstanceSwitcher"), "Tapping Servers must invoke ImpHost.openInstanceSwitcher")
            XCTAssertTrue(zbWV.isHidden, "Opening Servers should reveal Zone A")
            let afterView = try await zbWV.evaluateJavaScript("window.__impWorkbench.inspect().view") as? String
            XCTAssertEqual(afterView, initialView, "Opening Servers must not mutate Zone B's active view")
        }

        // 3. Reveal Zone A Servers view (even on RED before-fix so the screenshot is captured).
        let zaBooted = await waitForJS(zaWV, "document.getElementById('imp-root')?.dataset.zoneAReady === '1' && document.getElementById('imp-root')?.dataset.zoneAView === 'switcher'", timeout: 30, nav: zaNav)
        let zaErrs = (try? await zaWV.evaluateJavaScript("JSON.stringify(window.__zaErrs || [])") as? String) ?? "[]"
        XCTAssertTrue(zaBooted, "Zone A failed to boot to switcher: errs=\(zaErrs)")
        guard zaBooted else { return }

        zbWV.isHidden = true
        zoneAHandler.resetCounters()
        try await Task.sleep(nanoseconds: 300_000_000)
        try await capturePNG(zaWV, name: "03-zone-a-servers.png")

        let backVal = try await zaWV.evaluateJavaScript("""
        (() => {
          const btn = document.querySelector('[data-testid="switcher-back-btn"]');
          const r = btn?.getBoundingClientRect();
          const tb = document.querySelector('.imp-za-topbar');
          return JSON.stringify({
            exists: Boolean(btn),
            ariaLabel: btn?.getAttribute('aria-label') || '',
            text: (btn?.textContent || '').trim(),
            w: r ? r.width : 0,
            h: r ? r.height : 0,
            overflow: tb ? Math.max(0, tb.scrollWidth - tb.clientWidth) : -1,
          });
        })()
        """)
        let backRaw = try XCTUnwrap(backVal as? String)
        let back = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(backRaw.utf8)) as? [String: Any])
        XCTAssertEqual(back["exists"] as? Bool, true, "Zone A Servers must render a Back button when an active server exists (got \(backRaw))")
        if back["exists"] as? Bool == true {
            XCTAssertEqual(back["ariaLabel"] as? String, "Back to Home Lab")
            XCTAssertGreaterThanOrEqual((back["w"] as? Double) ?? 0, 44)
            XCTAssertGreaterThanOrEqual((back["h"] as? Double) ?? 0, 44)
            XCTAssertEqual((back["overflow"] as? Double) ?? -1, 0, "Zone A topbar must not overflow horizontally")

            // Tap Back -> returns to active workspace immediately via mode=auto without re-probing.
            _ = try await zaWV.evaluateJavaScript("document.querySelector('[data-testid=\"switcher-back-btn\"]').click(); true")
            let d1 = Date().addingTimeInterval(5)
            while Date() < d1 && zoneAHandler.openCalls.isEmpty {
                try await Task.sleep(nanoseconds: 50_000_000)
            }
            XCTAssertEqual(zoneAHandler.openCalls, [.init(pairingId: Self.pairA, mode: "auto")])
            XCTAssertEqual(zoneAHandler.probeCount, 0, "Back should resume active opened server without blocking on a probe")
            XCTAssertFalse(zbWV.isHidden, "Back must return to Zone B")
            let sentinel = try await zbWV.evaluateJavaScript("window.__warmSentinel") as? String
            XCTAssertEqual(sentinel, "keep-me-7874")
            let backSettled = await waitForJS(zaWV, "Boolean(document.querySelector('[data-testid=\"switcher-back-btn\"]:not([disabled])'))", timeout: 5)
            XCTAssertTrue(backSettled, "Back button should clear busy state once instance.open reply resolves")

            // Escape on switcher with no open overlay also returns to active workspace.
            zbWV.isHidden = true
            zoneAHandler.resetCounters()
            _ = try await zaWV.evaluateJavaScript("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); true")
            let d2 = Date().addingTimeInterval(5)
            while Date() < d2 && zoneAHandler.openCalls.isEmpty {
                try await Task.sleep(nanoseconds: 50_000_000)
            }
            XCTAssertEqual(zoneAHandler.openCalls, [.init(pairingId: Self.pairA, mode: "auto")])
            XCTAssertFalse(zbWV.isHidden)
            let escSettled = await waitForJS(zaWV, "Boolean(document.querySelector('[data-testid=\"switcher-back-btn\"]:not([disabled])'))", timeout: 5)
            XCTAssertTrue(escSettled)
        }

        // Tap active server row -> returns to active workspace immediately via mode=auto without re-probing.
        zbWV.isHidden = true
        zoneAHandler.resetCounters()
        _ = try await zaWV.evaluateJavaScript("document.querySelector('[data-testid=\"open-server-\(Self.pairA)\"]').click(); true")
        let d3 = Date().addingTimeInterval(5)
        while Date() < d3 && zoneAHandler.openCalls.isEmpty {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertEqual(zoneAHandler.openCalls, [.init(pairingId: Self.pairA, mode: "auto")])
        XCTAssertEqual(zoneAHandler.probeCount, 0, "Tapping active opened server row should resume immediately without re-probing")
        XCTAssertFalse(zbWV.isHidden)
        XCTAssertEqual(server.indexLoadCount, 1, "Zone B must not reload across Servers round-trip")
        let rowSettled = await waitForJS(zaWV, "Boolean(document.querySelector('[data-testid=\"switcher-back-btn\"]:not([disabled])'))", timeout: 5)
        XCTAssertTrue(rowSettled)

        // 4. First-run / 0 paired servers: Back is cleanly omitted.
        zbWV.isHidden = true
        _ = try await zaWV.evaluateJavaScript("""
        window.dispatchEvent(new CustomEvent('imp:zone-a', {
          detail: {
            type: 'registry_updated',
            registry: { v: 1, active_pairing_id: null, instances: [], prefs: { theme: 'dark', biometric_lock: false, auto_open_last_instance: false } },
            credentialPairingIds: [],
          },
        }));
        true
        """)
        let onOnboarding = await waitForJS(zaWV, "document.getElementById('imp-root')?.dataset.zoneAView === 'onboarding'", timeout: 10)
        XCTAssertTrue(onOnboarding)
        let hasAnyBack = try await zaWV.evaluateJavaScript("Boolean(document.querySelector('[data-testid=\"switcher-back-btn\"], [data-testid=\"header-back\"]'))") as? Bool
        XCTAssertEqual(hasAnyBack, false, "0-server onboarding must omit Back button")

        // 5. Pinning Servers to the bottom bar works and tapping the pinned button invokes openInstanceSwitcher.
        zbWV.isHidden = false
        _ = try await zbWV.evaluateJavaScript("document.querySelector('#imp-wb-nav-customize')?.click(); true")
        let reopened = await waitForJS(zbWV, "Boolean(document.querySelector('[data-page-id=\"servers\"] [data-action=\"nav-pin\"]'))", timeout: 10)
        XCTAssertTrue(reopened)
        _ = try await zbWV.evaluateJavaScript("document.querySelector('[data-page-id=\"servers\"] [data-action=\"nav-pin\"]')?.click(); true")
        let pinned = await waitForJS(zbWV, "Boolean(document.querySelector('[data-widget=\"workbench.nav\"] button[data-slot-id=\"servers\"]'))", timeout: 10)
        XCTAssertTrue(pinned, "Servers should be pinnable to the bottom bar like other views")
        _ = try await zbWV.evaluateJavaScript("document.querySelector('[data-action=\"nav-done\"]')?.click(); true")
        let beforeCount = zbHandler.ops.filter { $0 == "openInstanceSwitcher" }.count
        _ = try await zbWV.evaluateJavaScript("document.querySelector('[data-widget=\"workbench.nav\"] button[data-slot-id=\"servers\"]')?.click(); true")
        let d4 = Date().addingTimeInterval(5)
        while Date() < d4 && zbHandler.ops.filter({ $0 == "openInstanceSwitcher" }).count == beforeCount {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertEqual(zbHandler.ops.filter { $0 == "openInstanceSwitcher" }.count, beforeCount + 1)
        let stillView = try await zbWV.evaluateJavaScript("window.__impWorkbench.inspect().view") as? String
        XCTAssertEqual(stillView, initialView)

        // 6. workbench.navigate({ view: 'servers' }) also opens the host switcher without redirecting.
        zbWV.isHidden = false
        let beforeCmdCount = zbHandler.ops.filter { $0 == "openInstanceSwitcher" }.count
        _ = try await zbWV.callAsyncJavaScript(
            "await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'servers' });",
            arguments: [:], in: nil, contentWorld: .page
        )
        let d5 = Date().addingTimeInterval(5)
        while Date() < d5 && zbHandler.ops.filter({ $0 == "openInstanceSwitcher" }).count == beforeCmdCount {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertEqual(zbHandler.ops.filter { $0 == "openInstanceSwitcher" }.count, beforeCmdCount + 1)
        let afterCmdView = try await zbWV.evaluateJavaScript("window.__impWorkbench.inspect().view") as? String
        XCTAssertEqual(afterCmdView, initialView)
    }

    func testWebOnlyHostWithoutSwitcherCapabilityOmitsServersView() async throws {
        let testBundle = Bundle(for: Self.self)
        let seedURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_seed", withExtension: "mjs"))
        let pluginsURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_plugins", withExtension: "json"))
        let bundleRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        let assetMf = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: bundleRoot.appendingPathComponent("ui/dist/asset_manifest.json"))) as? [String: Any]
        )
        let assetHash = try XCTUnwrap(assetMf["asset_manifest_hash"] as? String)
        let rawPlugins = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: pluginsURL)) as? [[String: Any]])
        let enabled = rawPlugins.compactMap { $0["manifestEntry"] as? [String: Any] }
        let mvp: [String: Any] = [
            "ok": true, "ui_version": assetHash, "asset_manifest_hash": assetHash,
            "shell_url": "/shell.html", "user_name": "tester", "viewer_principal": "human:tester",
            "auth_required": false, "feedback_destination": true, "disabled": [], "enabled": enabled,
        ]
        let mvpJSON = String(decoding: try JSONSerialization.data(withJSONObject: mvp, options: [.sortedKeys]), as: UTF8.self)
            .replacingOccurrences(of: "<", with: "\\u003c")

        let server = try ServersTestLoopbackServer(bundleRoot: bundleRoot, assetHash: assetHash, seedJS: Data(contentsOf: seedURL))
        let port = try await server.start()
        defer { server.stop() }
        let origin = "http://127.0.0.1:\(port)"
        server.setIndexHTML(makeZoneBHTML(origin: origin, assetHash: assetHash, mvpJSON: mvpJSON))

        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let window = UIWindow(windowScene: scene)
        let vc = UIViewController()
        window.rootViewController = vc
        window.makeKeyAndVisible()
        Self.retainedWindows.append(window)

        let cfg = WebViewShell.makeConfiguration(dataStore: .nonPersistent(), userContentController: WKUserContentController())
        let nav = ServersNavTracker()
        let pinner = PinnedWebViewScrollDelegate()
        let wv = WebViewShell.makeWebView(configuration: cfg, surfaceColor: .black, navigationDelegate: nav, uiDelegate: nav, scrollPinner: pinner)
        wv.translatesAutoresizingMaskIntoConstraints = true
        wv.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        vc.view.addSubview(wv)
        defer {
            WebViewShell.teardown(wv, handlerNames: [], scrollPinner: pinner)
            window.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        nav.begin()
        wv.load(URLRequest(url: try XCTUnwrap(URL(string: "\(origin)/"))))
        let booted = await waitForJS(wv, "Boolean(window.__ready && document.querySelector('#imp-wb-nav-customize'))", timeout: 60, nav: nav)
        if !booted {
            let errs = await evalJSBounded(wv, "JSON.stringify(window.__errs || [])", timeout: 5, as: String.self) ?? "<timeout>"
            XCTFail("Web-only Zone B failed to boot: nav=\(nav.stateDescription) errs=\(errs) missing=\(server.missingPaths)")
            return
        }

        let navShown = await waitForRendered(wv, ["#imp-wb-nav-customize"])
        XCTAssertTrue(navShown, "The Views button must be on screen before it is clicked")
        _ = try await wv.evaluateJavaScript("document.querySelector('#imp-wb-nav-customize')?.click(); true")
        let open = await waitForJS(wv, "Boolean(document.querySelector('[data-part=\"nav-customize-overlay\"][open]'))", timeout: 10)
        XCTAssertTrue(open)
        let hasAnyServers = try await wv.evaluateJavaScript(
            "Boolean(document.querySelector('[data-action=\"open-instance-switcher\"], [data-page-id=\"servers\"], [data-slot-id=\"servers\"]'))"
        ) as? Bool
        XCTAssertEqual(hasAnyServers, false, "Web-only host without switcher.v1 must not expose a dead Servers entry")
    }

    func testInstanceViewManagerWarmResumePreservesStateWithoutReload() async throws {
        // Verify ZoneANativeEvent.switcherOpened wire encoding.
        let evActive = ZoneANativeEvent.switcherOpened(activePairingId: Self.pairA.uppercased()).toJSONValue()
        try evActive.validate(rejectTier1Keys: true)
        XCTAssertEqual(evActive, .object(["type": .string("switcher_opened"), "activePairingId": .string(Self.pairA)]))
        let evNil = ZoneANativeEvent.switcherOpened(activePairingId: nil).toJSONValue()
        XCTAssertEqual(evNil, .object(["type": .string("switcher_opened"), "activePairingId": .null]))

        let bundleRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        let server = try ServersTestLoopbackServer(bundleRoot: bundleRoot, assetHash: "0000000000000000", seedJS: Data())
        let port = try await server.start()
        defer { server.stop() }
        let origin = "http://127.0.0.1:\(port)"
        server.setIndexHTML("""
        <!doctype html><html><body><div id="ok">live</div><script>
          window.__events = [];
          if (window.ImpHost && window.ImpHost.lifecycle) {
            window.ImpHost.lifecycle.onPause(() => window.__events.push('pause'));
            window.ImpHost.lifecycle.onResume(() => window.__events.push('resume'));
          }
          window.__booted = true;
        </script></body></html>
        """)

        let serverURL = try NormalizedServerURL.parse(origin, requireExplicitScheme: true)
        let pairingUUID = UUID()
        let pairingId = pairingUUID.uuidString.lowercased()
        let instance = SavedInstance(
            pairingId: pairingId,
            instanceId: Self.instA,
            baseURL: serverURL.baseURLString,
            displayName: "Home Lab",
            handshake: CachedHandshake(
                protocolVersion: 1,
                minProtocolVersion: 1,
                uiVersion: "7c3a91e4f0b28d11",
                authModes: ["device_pair"],
                capabilities: []
            )
        )
        let nowMs = EpochClock.nowMs()
        let credStore = InMemoryCredentialStore()
        var creds = PairingCredentials(
            pairingId: pairingId,
            origin: serverURL.origin.serialized,
            basePath: serverURL.basePath,
            instanceId: Self.instA,
            deviceId: "dev_test",
            principal: "human:tester",
            scopes: ["read", "write"],
            accessToken: "tok_access",
            accessExpiresAtMs: nowMs + 3_600_000,
            refreshToken: "tok_refresh",
            refreshExpiresAtMs: nowMs + 86_400_000
        )
        try credStore.save(creds)
        let regStore = try InMemoryRegistryStore()
        try regStore.save(InstanceRegistry(activePairingId: pairingId, instances: [instance]))
        let partitions = WebKitPartitionManager()
        let apiClient = ImpromptuAPIClient(transport: URLSessionHTTPTransport(), appVersion: "0.0.1")
        let coordinator = PairingCoordinator(
            apiClient: apiClient,
            credentialStore: credStore,
            registryStore: regStore,
            partitionManager: partitions
        )

        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let window = UIWindow(windowScene: scene)
        let vc = UIViewController()
        let host = UIView(frame: CGRect(x: 0, y: 0, width: 402, height: 874))
        vc.view.addSubview(host)
        window.rootViewController = vc
        window.makeKeyAndVisible()
        Self.retainedWindows.append(window)

        let manager = InstanceViewManager(coordinator: coordinator, hostContainer: host)
        partitions.attach(manager: manager)
        defer {
            manager.destroySlot(pairingId: pairingId)
            window.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        XCTAssertFalse(manager.canResumeWarmSlot(pairingId: pairingId))
        await manager.openOnline(
            instance: instance,
            serverURL: serverURL,
            entryURL: try XCTUnwrap(URL(string: "\(origin)/")),
            session: nil,
            route: nil
        )
        let warmDeadline = Date().addingTimeInterval(15)
        while Date() < warmDeadline && !manager.canResumeWarmSlot(pairingId: pairingId) {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertTrue(manager.canResumeWarmSlot(pairingId: pairingId), "Loaded online slot must be warm-resumable")
        XCTAssertEqual(server.indexLoadCount, 1)

        let slotWV = try XCTUnwrap(Self.findWebView(in: host))
        _ = try await slotWV.evaluateJavaScript("window.__slotSentinel = 'draft-intact'; true")

        // Simulate entering Zone A Servers (deactivate) and returning via Back (resumeWarmSlot).
        manager.deactivateActiveSlot()
        XCTAssertNil(manager.activePairingId)
        XCTAssertTrue(manager.canResumeWarmSlot(pairingId: pairingId))
        let allowedReg = await coordinator.canResumeWarm(pairingId: pairingId)
        XCTAssertNotNil(allowedReg)

        let mode = manager.resumeWarmSlot(pairingId: pairingId)
        XCTAssertEqual(mode, .online)
        XCTAssertEqual(manager.activePairingId, pairingId)
        XCTAssertEqual(server.indexLoadCount, 1, "Warm resume must NOT reload the Zone B WKWebView")
        let sentinel = try await slotWV.evaluateJavaScript("window.__slotSentinel") as? String
        XCTAssertEqual(sentinel, "draft-intact")
        let sawResume = await waitForJS(slotWV, "window.__events.includes('pause') && window.__events.includes('resume')", timeout: 5)
        XCTAssertTrue(sawResume, "Warm resume must emit pause on hide and resume on return")

        // Fail-closed: requiresRepair or missing credentials blocks canResumeWarm; destroySlot blocks resumeWarmSlot.
        creds.requiresRepair = true
        try credStore.save(creds)
        let repairReg = await coordinator.canResumeWarm(pairingId: pairingId)
        XCTAssertNil(repairReg)
        try credStore.delete(pairingId: pairingId)
        let missingReg = await coordinator.canResumeWarm(pairingId: pairingId)
        XCTAssertNil(missingReg)

        manager.destroySlot(pairingId: pairingId)
        XCTAssertFalse(manager.canResumeWarmSlot(pairingId: pairingId))
        XCTAssertNil(manager.resumeWarmSlot(pairingId: pairingId))
        try? await WKWebsiteDataStore.remove(forIdentifier: pairingUUID)
    }

    func testZoneBSwipeBackWalksHistoryAndNeverHijacksToServers() async throws {
        // 1. Real RootViewController gesture contract: Zone A keeps its 1-finger back gesture and
        //    disables WKWebView back-forward swipe; Zone B container must have ZERO 1-finger
        //    edge/pan recognizers so 1-finger swipe-back never dumps to Servers (even at root).
        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let root = RootViewController(configuration: AppConfiguration.current())
        root.loadViewIfNeeded()
        XCTAssertFalse(root.zoneAWebView.allowsBackForwardNavigationGestures, "Zone A must keep WKWebView back-forward swipe disabled")
        let zoneBHost = try XCTUnwrap(
            root.view.subviews.first(where: { $0 !== root.zoneAWebView && $0.accessibilityIdentifier != "imp-ui-bundle-banner" }),
            "Expected Zone B container subview"
        )
        let zoneBPans = (zoneBHost.gestureRecognizers ?? []).compactMap { $0 as? UIPanGestureRecognizer }
        let singleFingerPans = zoneBPans.filter { $0.minimumNumberOfTouches <= 1 }
        XCTAssertTrue(
            singleFingerPans.isEmpty,
            "Zone B must have zero 1-finger pan/edge gesture recognizers hijacking swipe-back to Servers, found: \(singleFingerPans)"
        )
        let twoFingerEscape = try XCTUnwrap(
            zoneBPans.first(where: { $0.minimumNumberOfTouches == 2 }),
            "Zone B must retain a non-spoofable 2-finger left-edge escape pan"
        )
        XCTAssertEqual(twoFingerEscape.maximumNumberOfTouches, 2)
        XCTAssertFalse(twoFingerEscape.delaysTouchesBegan)
        XCTAssertFalse(root.gestureRecognizerShouldBegin(twoFingerEscape), "Must reject < 2 touches")
        XCTAssertFalse(root.gestureRecognizer(twoFingerEscape, shouldBeRequiredToFailBy: UIPanGestureRecognizer()))
        XCTAssertTrue(root.gestureRecognizer(twoFingerEscape, shouldRecognizeSimultaneouslyWith: UIPanGestureRecognizer()))
        XCTAssertFalse(RootViewController.shouldBeginZoneBEscapePan(touchStartXs: [8], velocity: CGPoint(x: 500, y: 0)))
        XCTAssertFalse(RootViewController.shouldBeginZoneBEscapePan(touchStartXs: [12, 120], velocity: CGPoint(x: 500, y: 0)))
        XCTAssertFalse(RootViewController.shouldBeginZoneBEscapePan(touchStartXs: [12, 24], velocity: CGPoint(x: 40, y: 300)))
        XCTAssertFalse(RootViewController.shouldBeginZoneBEscapePan(touchStartXs: [12, 24], velocity: CGPoint(x: -400, y: 0)))
        XCTAssertTrue(RootViewController.shouldBeginZoneBEscapePan(touchStartXs: [12, 36], velocity: CGPoint(x: 400, y: 20)))

        // 2. Real InstanceViewManager Zone B slot + real bundled Workbench:
        //    allowsBackForwardNavigationGestures must be enabled, multi-step navigation
        //    (Chat -> Thread -> Settings -> Updates) must walk backward cleanly via WKWebView.goBack()
        //    without reloading or exiting to Zone A, and canGoBack must be false at root.
        let testBundle = Bundle(for: Self.self)
        let seedURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_seed", withExtension: "mjs"))
        let pluginsURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_plugins", withExtension: "json"))
        let bundleRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        let assetMf = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: bundleRoot.appendingPathComponent("ui/dist/asset_manifest.json"))) as? [String: Any]
        )
        let assetHash = try XCTUnwrap(assetMf["asset_manifest_hash"] as? String)
        let rawPlugins = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: pluginsURL)) as? [[String: Any]])
        let enabled = rawPlugins.compactMap { $0["manifestEntry"] as? [String: Any] }
        let mvp: [String: Any] = [
            "ok": true, "ui_version": assetHash, "asset_manifest_hash": assetHash,
            "shell_url": "/shell.html", "user_name": "tester", "viewer_principal": "human:tester",
            "auth_required": false, "feedback_destination": true, "disabled": [], "enabled": enabled,
        ]
        let mvpJSON = String(decoding: try JSONSerialization.data(withJSONObject: mvp, options: [.sortedKeys]), as: UTF8.self)
            .replacingOccurrences(of: "<", with: "\\u003c")

        let server = try ServersTestLoopbackServer(bundleRoot: bundleRoot, assetHash: assetHash, seedJS: Data(contentsOf: seedURL))
        let port = try await server.start()
        defer { server.stop() }
        let origin = "http://127.0.0.1:\(port)"
        server.setIndexHTML(makeZoneBHTML(origin: origin, assetHash: assetHash, mvpJSON: mvpJSON))

        let serverURL = try NormalizedServerURL.parse(origin, requireExplicitScheme: true)
        let pairingUUID = UUID()
        let pairingId = pairingUUID.uuidString.lowercased()
        let instance = SavedInstance(
            pairingId: pairingId,
            instanceId: Self.instA,
            baseURL: serverURL.baseURLString,
            displayName: "Home Lab",
            handshake: CachedHandshake(
                protocolVersion: 1,
                minProtocolVersion: 1,
                uiVersion: "7c3a91e4f0b28d11",
                authModes: ["device_pair"],
                capabilities: []
            )
        )
        let credStore = InMemoryCredentialStore()
        let regStore = try InMemoryRegistryStore()
        try regStore.save(InstanceRegistry(activePairingId: pairingId, instances: [instance]))
        let partitions = WebKitPartitionManager()
        let coordinator = PairingCoordinator(
            apiClient: ImpromptuAPIClient(transport: URLSessionHTTPTransport(), appVersion: "0.0.1"),
            credentialStore: credStore,
            registryStore: regStore,
            partitionManager: partitions
        )

        let window = UIWindow(windowScene: scene)
        let vc = UIViewController()
        let host = UIView(frame: CGRect(x: 0, y: 0, width: 402, height: 874))
        vc.view.addSubview(host)
        window.rootViewController = vc
        window.makeKeyAndVisible()
        Self.retainedWindows.append(window)

        let manager = InstanceViewManager(coordinator: coordinator, hostContainer: host)
        partitions.attach(manager: manager)
        defer {
            manager.destroySlot(pairingId: pairingId)
            window.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        await manager.openOnline(
            instance: instance,
            serverURL: serverURL,
            entryURL: try XCTUnwrap(URL(string: "\(origin)/?view=chat")),
            session: nil,
            route: nil
        )
        let slotWV = try XCTUnwrap(Self.findWebView(in: host))
        XCTAssertTrue(
            slotWV.allowsBackForwardNavigationGestures,
            "Zone B WKWebView must enable native allowsBackForwardNavigationGestures for 1-finger swipe-back"
        )
        let warmDeadline = Date().addingTimeInterval(30)
        while Date() < warmDeadline && !manager.canResumeWarmSlot(pairingId: pairingId) {
            try await Task.sleep(nanoseconds: 80_000_000)
        }
        XCTAssertTrue(manager.canResumeWarmSlot(pairingId: pairingId), "Zone B slot must finish loading")
        let booted = await waitForJS(slotWV, "Boolean(window.__ready && window.__impWorkbench)", timeout: 60)
        XCTAssertTrue(booted, "Zone B Workbench failed to boot: missing=\(server.missingPaths)")
        guard booted else { return }

        XCTAssertFalse(slotWV.canGoBack, "Root view must start with canGoBack == false")
        _ = try await slotWV.evaluateJavaScript("window.__histSentinel = 'no-reload'; true")

        // Navigate Chat -> Thread -> Settings -> Updates.
        _ = try await slotWV.callAsyncJavaScript(
            "await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-1' });",
            arguments: [:], in: nil, contentWorld: .page
        )
        let onThread = await waitForJS(slotWV, "new URLSearchParams(location.search).get('thread') === 'msg-1'", timeout: 10)
        XCTAssertTrue(onThread)
        _ = try await slotWV.callAsyncJavaScript(
            "await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'settings' });",
            arguments: [:], in: nil, contentWorld: .page
        )
        let onSettings = await waitForJS(slotWV, "window.__impWorkbench.inspect().view === 'settings' && !new URLSearchParams(location.search).get('section')", timeout: 10)
        XCTAssertTrue(onSettings)
        _ = try await slotWV.callAsyncJavaScript(
            "await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'settings', section: 'updates' });",
            arguments: [:], in: nil, contentWorld: .page
        )
        let onUpdates = await waitForJS(slotWV, "new URLSearchParams(location.search).get('section') === 'updates'", timeout: 10)
        XCTAssertTrue(onUpdates)
        XCTAssertTrue(slotWV.canGoBack)

        // Walk backward: Updates -> Settings -> Thread -> Chat.
        slotWV.goBack()
        let backSettings = await waitForJS(slotWV, "window.__impWorkbench.inspect().view === 'settings' && !new URLSearchParams(location.search).get('section')", timeout: 10)
        XCTAssertTrue(backSettings, "Back from Settings->Updates must return to Settings")
        slotWV.goBack()
        let backThread = await waitForJS(slotWV, "window.__impWorkbench.inspect().view === 'chat' && new URLSearchParams(location.search).get('thread') === 'msg-1'", timeout: 10)
        XCTAssertTrue(backThread, "Back from Settings must return to Chat thread")
        slotWV.goBack()
        let backChat = await waitForJS(slotWV, "window.__impWorkbench.inspect().view === 'chat' && !new URLSearchParams(location.search).get('thread')", timeout: 10)
        XCTAssertTrue(backChat, "Back from Thread must return to Chat feed")
        XCTAssertFalse(slotWV.canGoBack, "At root Chat view, canGoBack must be false")
        XCTAssertEqual(manager.activePairingId, pairingId, "Zone B must remain active (never dumped to Servers)")
        XCTAssertEqual(server.indexLoadCount, 1, "Back navigation must not reload Zone B")
        let sentinel = try await slotWV.evaluateJavaScript("window.__histSentinel") as? String
        XCTAssertEqual(sentinel, "no-reload")

        // 3. Jetsam must synchronously invalidate warmResumeMode so a blank WKWebView is never resumed.
        slotWV.navigationDelegate?.webViewWebContentProcessDidTerminate?(slotWV)
        XCTAssertFalse(
            manager.canResumeWarmSlot(pairingId: pairingId),
            "webViewWebContentProcessDidTerminate must synchronously clear warmResumeMode"
        )

        manager.destroySlot(pairingId: pairingId)
        try? await WKWebsiteDataStore.remove(forIdentifier: pairingUUID)
    }

    func testZoneASwitcherQueryReloadStaysOnSwitcherWithoutAutoOpen() async throws {
        let wwwRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent(ImpromptuConstants.bundledZoneADirectory, isDirectory: true))
        let nowMs = EpochClock.nowMs()
        let handler = RecordingZoneAHandler(
            registry: makeSampleRegistry(nowMs: nowMs, autoOpen: true),
            credentialPairingIds: [Self.pairA],
            handshake: makeSampleHandshake()
        )
        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let window = UIWindow(windowScene: scene)
        let vc = UIViewController()
        window.rootViewController = vc
        window.makeKeyAndVisible()
        Self.retainedWindows.append(window)

        let ucc = WKUserContentController()
        ucc.addScriptMessageHandler(handler, contentWorld: .page, name: ImpromptuConstants.zoneAHandlerName)
        ucc.addUserScript(WKUserScript(
            source: """
            window.__zaErrs = [];
            window.__zaViews = [];
            window.addEventListener('error', (e) => window.__zaErrs.push(String(e.message || e)), true);
            window.addEventListener('unhandledrejection', (e) => window.__zaErrs.push('rej:' + String(e.reason)));
            new MutationObserver(() => {
              const v = document.getElementById('imp-root')?.dataset.zoneAView;
              if (v && window.__zaViews[window.__zaViews.length - 1] !== v) window.__zaViews.push(v);
            }).observe(document.documentElement, { subtree: true, attributes: true, attributeFilter: ['data-zone-a-view'] });
            """,
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))
        let cfg = WebViewShell.makeConfiguration(dataStore: .nonPersistent(), userContentController: ucc)
        cfg.setURLSchemeHandler(ZoneASchemeHandler(wwwRoot: wwwRoot), forURLScheme: ImpromptuConstants.zoneAScheme)
        let nav = ServersNavTracker()
        let pinner = PinnedWebViewScrollDelegate()
        let wv = WebViewShell.makeWebView(configuration: cfg, surfaceColor: .black, navigationDelegate: nav, uiDelegate: nav, scrollPinner: pinner)
        wv.translatesAutoresizingMaskIntoConstraints = true
        wv.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        vc.view.addSubview(wv)
        defer {
            WebViewShell.teardown(wv, handlerNames: [ImpromptuConstants.zoneAHandlerName], scrollPinner: pinner)
            window.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        nav.begin()
        wv.load(URLRequest(url: try XCTUnwrap(URL(string: "capacitor://localhost/index.html?view=switcher"))))
        let ready = await waitForJS(
            wv,
            "document.getElementById('imp-root')?.dataset.zoneAReady === '1'",
            timeout: 30,
            nav: nav
        )
        let errs = await evalJSBounded(wv, "JSON.stringify(window.__zaErrs || [])", timeout: 5, as: String.self) ?? "<timeout>"
        XCTAssertTrue(ready, "Zone A ?view=switcher failed to boot: nav=\(nav.stateDescription) errs=\(errs)")
        guard ready else { return }

        XCTAssertEqual(errs, "[]", "Zone A must boot with 0 JS errors")
        XCTAssertTrue(handler.openCalls.isEmpty, "?view=switcher reload must NOT auto-open out of Servers even with auto_open_last_instance=true")
        let view = await evalJSBounded(wv, "document.getElementById('imp-root')?.dataset.zoneAView || ''", timeout: 5, as: String.self)
        XCTAssertEqual(view, "switcher")
        let views = await evalJSBounded(wv, "JSON.stringify(window.__zaViews || [])", timeout: 5, as: String.self) ?? "[]"
        XCTAssertFalse(views.contains("onboarding"), "Must not flash onboarding during ?view=switcher reload: \(views)")
        let hasBack = await evalJSBounded(wv, "Boolean(document.querySelector('[data-testid=\"switcher-back-btn\"]'))", timeout: 5, as: Bool.self)
        XCTAssertEqual(hasBack, true)
        let entryBorder = await evalJSBounded(
            wv,
            "getComputedStyle(document.querySelector('.imp-za-server-entry[data-active=\"true\"]')).borderInlineStartWidth",
            timeout: 5,
            as: String.self
        )
        XCTAssertEqual(entryBorder, "0px", "Active server entry must not draw a duplicate left accent bar")
        // Wait for the background refreshStatuses() probe so the active server badge is live (Online, not stale Offline).
        let sawOnline = await waitForJS(wv, "document.querySelector('[data-testid=\"open-server-\(Self.pairA)\"]')?.textContent?.includes('Online') === true", timeout: 5)
        XCTAssertTrue(sawOnline, "Background refreshStatuses() must update active server badge to Online after ?view=switcher reload")
        try await capturePNG(wv, name: "04-zone-a-servers-switcher-reload.png")
    }

    func testRootViewControllerEscapeKeychainErrorAndInactiveFallback() async throws {
        let bundleRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        let server = try ServersTestLoopbackServer(bundleRoot: bundleRoot, assetHash: "0000000000000000", seedJS: Data())
        let port = try await server.start()
        defer { server.stop() }
        let origin = "http://127.0.0.1:\(port)"
        server.setIndexHTML("<!doctype html><html><body><div id='ok'>ok</div><script>window.__ok = true;</script></body></html>")

        let serverURL = try NormalizedServerURL.parse(origin, requireExplicitScheme: true)
        let pairingUUID = UUID()
        let pairingA = pairingUUID.uuidString.lowercased()
        let pairingB = UUID().uuidString.lowercased()
        let handshake = CachedHandshake(
            protocolVersion: 1, minProtocolVersion: 1, uiVersion: "7c3a91e4f0b28d11",
            authModes: ["device_pair"], capabilities: []
        )
        let instA = SavedInstance(
            pairingId: pairingA, instanceId: Self.instA, baseURL: serverURL.baseURLString,
            displayName: "Home Lab", handshake: handshake
        )
        let instB = SavedInstance(
            pairingId: pairingB, instanceId: "inst_0123456789abcdef0123456789abcdef",
            baseURL: "https://work.example.ts.net", displayName: "Work Lab", handshake: handshake
        )
        let registry = InstanceRegistry(
            activePairingId: pairingA,
            instances: [instA, instB],
            prefs: RegistryPrefs(autoOpenLastInstance: false)
        )
        let credStore = FailingListCredentialStore()
        let nowMs = EpochClock.nowMs()
        try credStore.save(PairingCredentials(
            pairingId: pairingA, origin: serverURL.origin.serialized, basePath: serverURL.basePath,
            instanceId: Self.instA, deviceId: "dev_test", principal: "human:tester",
            scopes: ["read", "write"], accessToken: "tok_a", accessExpiresAtMs: nowMs + 3_600_000,
            refreshToken: "tok_r", refreshExpiresAtMs: nowMs + 86_400_000
        ))
        let regStore = try InMemoryRegistryStore(initial: registry)

        let root = RootViewController(
            configuration: AppConfiguration.current(),
            credentialStore: credStore,
            registryStore: regStore
        )
        // 1. Before viewDidLoad (zoneAReady == false), a transient Keychain error must NOT emit registry_updated([]).
        credStore.setFailList(true)
        await root.emitRegistryUpdated(registry)
        XCTAssertTrue(root.pendingZoneAEvents.isEmpty, "Transient Keychain error must not synthesize empty credentialPairingIds")
        credStore.setFailList(false)
        await root.emitRegistryUpdated(registry)
        XCTAssertEqual(root.pendingZoneAEvents.count, 1)

        // 2. Mount RootViewController with an active Zone B slot and verify accessibilityPerformEscape
        //    steps back inside Zone B before exiting to Zone A at root.
        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        window.rootViewController = root
        window.makeKeyAndVisible()
        Self.retainedWindows.append(window)
        defer {
            root.instanceManager.destroySlot(pairingId: pairingA)
            window.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        await root.instanceManager.openOnline(
            instance: instA, serverURL: serverURL,
            entryURL: try XCTUnwrap(URL(string: "\(origin)/?view=chat")),
            session: nil, route: nil
        )
        root.showZoneB()
        let warmDeadline = Date().addingTimeInterval(15)
        while Date() < warmDeadline && !root.instanceManager.canResumeWarmSlot(pairingId: pairingA) {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertTrue(root.instanceManager.canResumeWarmSlot(pairingId: pairingA))
        let slotWV = try XCTUnwrap(Self.findWebView(in: root.zoneBContainer))
        _ = try await slotWV.evaluateJavaScript("history.pushState(null, '', '/?view=settings'); true")
        XCTAssertTrue(root.instanceManager.canGoBackInActiveSlot)

        // First escape steps back inside Zone B (stays in Zone B, NOT Zone A!).
        XCTAssertTrue(root.accessibilityPerformEscape())
        XCTAssertFalse(root.zoneBContainer.isHidden, "Escape with in-app history must stay in Zone B")
        let backToChat = await waitForJS(slotWV, "location.search === '?view=chat'", timeout: 5)
        XCTAssertTrue(backToChat)
        XCTAssertFalse(root.instanceManager.canGoBackInActiveSlot)

        // Second escape (at root) exits to Zone A as the VoiceOver escape hatch.
        XCTAssertTrue(root.accessibilityPerformEscape())
        XCTAssertTrue(root.zoneBContainer.isHidden)
        XCTAssertEqual(root.resumablePairingId, pairingA)

        // 3. Inactive server B fallback while Zone A is shown must preserve resumablePairingId == A.
        root.instanceViewManager(
            root.instanceManager,
            didFallback: pairingB,
            reason: .authRequired,
            registry: registry,
            revoked: false
        )
        XCTAssertEqual(root.resumablePairingId, pairingA, "Inactive server fallback must not clear active server's resumable slot")

        // 4. Resume Zone B and verify completed 2-finger escape pan opens Zone A with allowResume=true,
        //    and a deferred Zone A jetsam reloads with ?view=switcher.
        XCTAssertEqual(root.instanceManager.resumeWarmSlot(pairingId: pairingA), .online)
        root.showZoneB()
        root.webViewWebContentProcessDidTerminate(root.zoneAWebView)
        let endedPan = StubEndedPanRecognizer(state: .ended, translation: CGPoint(x: 120, y: 0), velocity: CGPoint(x: 200, y: 0))
        root.handleEscapeEdgePan(endedPan)
        XCTAssertTrue(root.zoneBContainer.isHidden)
        XCTAssertEqual(root.resumablePairingId, pairingA)
        let reloadDeadline = Date().addingTimeInterval(10)
        while Date() < reloadDeadline && root.zoneAWebView.url?.query != "view=switcher" {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertEqual(root.zoneAWebView.url?.query, "view=switcher", "Deferred Zone A reload on showZoneA(allowResume: true) must load ?view=switcher")

        // 5. Embedded Servers view: Zone A sits over the requested part of the still-active Zone B
        //    page, refuses decoy-sized frames, and every exit restores the full-window layout.
        XCTAssertEqual(root.instanceManager.resumeWarmSlot(pairingId: pairingA), .online)
        root.showZoneB()
        root.view.layoutIfNeeded()
        let fullFrame = root.zoneAWebView.frame
        func setFrame(_ spec: SwitcherFrameSpec, from pairingId: String) -> Bool {
            root.instanceViewManager(root.instanceManager, setSwitcherFrame: spec, from: pairingId, sourceView: slotWV)
        }
        let page = slotWV.bounds
        let spec = try SwitcherFrameSpec(
            visible: true, x: 0, y: 100, width: Double(page.width), height: Double(page.height) - 180,
            theme: "default", scheme: "dark", backgroundColor: "#101012"
        )
        XCTAssertFalse(
            root.instanceViewManager(root.instanceManager, performSwitcherAction: .settings, from: pairingA),
            "Actions are ignored until the view is embedded"
        )
        let embedDeadline = Date().addingTimeInterval(15)
        while Date() < embedDeadline && !setFrame(spec, from: pairingA) {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertTrue(root.isSwitcherEmbedded)
        XCTAssertFalse(root.zoneBContainer.isHidden, "Zone B must stay visible around the embed")
        XCTAssertEqual(root.instanceManager.activePairingId, pairingA, "Embedding must not deactivate the slot")
        XCTAssertFalse(root.zoneAWebView.accessibilityElementsHidden)
        XCTAssertEqual(root.zoneAWebView.frame.minY, 100, accuracy: 1)
        XCTAssertEqual(root.zoneAWebView.frame.height, page.height - 180, accuracy: 1)
        let zoneAIndex = try XCTUnwrap(root.view.subviews.firstIndex(of: root.zoneAWebView))
        let zoneBIndex = try XCTUnwrap(root.view.subviews.firstIndex(of: root.zoneBContainer))
        XCTAssertGreaterThan(zoneAIndex, zoneBIndex)
        XCTAssertTrue(root.instanceViewManager(root.instanceManager, performSwitcherAction: .refresh, from: pairingA))

        let decoy = try SwitcherFrameSpec(visible: true, x: 0, y: 300, width: 120, height: 44)
        XCTAssertFalse(setFrame(decoy, from: pairingA), "A page must not crop Zone A to one button")
        XCTAssertFalse(setFrame(spec, from: pairingB), "Only the hosting server may move the embed")
        XCTAssertEqual(root.zoneAWebView.frame.minY, 100, accuracy: 1, "Refused frames keep the last good one")

        XCTAssertTrue(setFrame(try SwitcherFrameSpec(visible: false), from: pairingA))
        XCTAssertFalse(root.isSwitcherEmbedded)
        XCTAssertEqual(root.zoneAWebView.frame, fullFrame)
        XCTAssertTrue(root.zoneAWebView.accessibilityElementsHidden)

        XCTAssertTrue(setFrame(spec, from: pairingA))
        root.instanceViewManager(root.instanceManager, didLosePageFor: pairingA)
        XCTAssertFalse(root.isSwitcherEmbedded, "Losing the hosting page must close the embed")

        XCTAssertTrue(setFrame(spec, from: pairingA))
        root.showZoneA(allowResume: true)
        XCTAssertFalse(root.isSwitcherEmbedded)
        XCTAssertEqual(root.zoneAWebView.frame, fullFrame)
        XCTAssertTrue(root.zoneAWebView.isUserInteractionEnabled)
        XCTAssertEqual(root.resumablePairingId, pairingA)
        XCTAssertFalse(setFrame(spec, from: pairingA), "A hidden Zone B page must not bring Zone A forward")

        root.instanceManager.destroySlot(pairingId: pairingA)
        try? await WKWebsiteDataStore.remove(forIdentifier: pairingUUID)
    }

    /// Captures the composited window, so native layering of Zone A over Zone B is visible.
    private func captureWindowPNG(_ window: UIWindow, name: String) throws {
        let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
            window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
        }
        let data = try XCTUnwrap(image.pngData(), "PNG encode failed for \(name)")
        if let dir = outputDirectory() {
            try data.write(to: dir.appendingPathComponent(name), options: .atomic)
        }
        let att = XCTAttachment(data: data, uniformTypeIdentifier: "public.png")
        att.name = name
        att.lifetime = .keepAlways
        add(att)
    }

    /// Window-coordinate frame of a page element, or nil when it is missing or not rendered.
    private func pageRect(_ wv: WKWebView, _ selector: String) async -> CGRect? {
        let js = """
        (() => {
          const el = document.querySelector('\(selector)');
          if (!el || getComputedStyle(el).visibility !== 'visible') return '';
          const r = el.getBoundingClientRect();
          return r.width > 0 && r.height > 0 ? [r.x, r.y, r.width, r.height].join(',') : '';
        })()
        """
        guard let raw = await evalJSBounded(wv, js, as: String.self) else { return nil }
        let n = raw.split(separator: ",").compactMap { Double($0) }
        guard n.count == 4 else { return nil }
        return wv.convert(CGRect(x: n[0], y: n[1], width: n[2], height: n[3]), to: nil)
    }

    /// Workbench keeps its chrome hidden until plugins register, which can be after `__ready`.
    private func waitForRendered(_ wv: WKWebView, _ selectors: [String], timeout: TimeInterval = 30) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            var missing = false
            for selector in selectors where !missing {
                missing = await pageRect(wv, selector) == nil
            }
            if !missing { return true }
            try? await Task.sleep(nanoseconds: 80_000_000)
        }
        return false
    }

    private func waitUntil(_ timeout: TimeInterval, _ condition: @MainActor () -> Bool) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() { return true }
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
        return condition()
    }

    /// End to end: the real app controller, bundled Workbench, and bundled Zone A. Opening Servers
    /// must leave Workbench's top bar, tab bar, and message box on screen around the server list.
    func testOpeningServersKeepsWorkbenchChromeVisible() async throws {
        let testBundle = Bundle(for: Self.self)
        let seedURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_seed", withExtension: "mjs"))
        let pluginsURL = try XCTUnwrap(testBundle.url(forResource: "visual_matrix_plugins", withExtension: "json"))
        let bundleRoot = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        let assetMf = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: bundleRoot.appendingPathComponent("ui/dist/asset_manifest.json"))) as? [String: Any]
        )
        let assetHash = try XCTUnwrap(assetMf["asset_manifest_hash"] as? String)
        let rawPlugins = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: pluginsURL)) as? [[String: Any]])
        let mvp: [String: Any] = [
            "ok": true, "ui_version": assetHash, "asset_manifest_hash": assetHash,
            "shell_url": "/shell.html", "user_name": "tester", "viewer_principal": "human:tester",
            "auth_required": false, "feedback_destination": true, "disabled": [],
            "enabled": rawPlugins.compactMap { $0["manifestEntry"] as? [String: Any] },
        ]
        let mvpJSON = String(decoding: try JSONSerialization.data(withJSONObject: mvp, options: [.sortedKeys]), as: UTF8.self)
            .replacingOccurrences(of: "<", with: "\\u003c")

        let server = try ServersTestLoopbackServer(bundleRoot: bundleRoot, assetHash: assetHash, seedJS: Data(contentsOf: seedURL))
        let port = try await server.start()
        defer { server.stop() }
        let origin = "http://127.0.0.1:\(port)"
        server.setIndexHTML(makeZoneBHTML(origin: origin, assetHash: assetHash, mvpJSON: mvpJSON))

        let serverURL = try NormalizedServerURL.parse(origin, requireExplicitScheme: true)
        let pairingUUID = UUID()
        let pairingId = pairingUUID.uuidString.lowercased()
        let instance = SavedInstance(
            pairingId: pairingId, instanceId: Self.instA, baseURL: serverURL.baseURLString,
            displayName: "Home Lab",
            handshake: CachedHandshake(
                protocolVersion: 1, minProtocolVersion: 1, uiVersion: assetHash,
                authModes: ["device_pair"], capabilities: []
            )
        )
        let nowMs = EpochClock.nowMs()
        let credStore = InMemoryCredentialStore()
        try credStore.save(PairingCredentials(
            pairingId: pairingId, origin: serverURL.origin.serialized, basePath: serverURL.basePath,
            instanceId: Self.instA, deviceId: "dev_test", principal: "human:tester",
            scopes: ["read", "write"], accessToken: "tok_a", accessExpiresAtMs: nowMs + 3_600_000,
            refreshToken: "tok_r", refreshExpiresAtMs: nowMs + 86_400_000
        ))
        let root = RootViewController(
            configuration: AppConfiguration.current(),
            credentialStore: credStore,
            registryStore: try InMemoryRegistryStore(initial: InstanceRegistry(
                activePairingId: pairingId,
                instances: [instance],
                prefs: RegistryPrefs(autoOpenLastInstance: false)
            ))
        )
        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = root
        window.makeKeyAndVisible()
        Self.retainedWindows.append(window)
        defer {
            root.instanceManager.destroySlot(pairingId: pairingId)
            window.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        await root.instanceManager.openOnline(
            instance: instance, serverURL: serverURL,
            entryURL: try XCTUnwrap(URL(string: "\(origin)/?view=chat")),
            session: nil, route: nil
        )
        root.showZoneB()
        let page = try XCTUnwrap(Self.findWebView(in: root.zoneBContainer))
        let booted = await waitForJS(
            page,
            "Boolean(window.__ready && window.ImpHost && window.ImpHost.switcher && document.querySelector('#imp-wb-nav-customize'))",
            timeout: 60
        )
        let errs = await evalJSBounded(page, "JSON.stringify(window.__errs || [])", timeout: 5, as: String.self) ?? "<timeout>"
        XCTAssertTrue(booted, "Workbench failed to boot: errs=\(errs) missing=\(server.missingPaths)")
        guard booted else { return }
        let zoneA = try XCTUnwrap(root.zoneAWebView)
        let listReady = await waitForJS(zoneA, "document.getElementById('imp-root')?.dataset.zoneAReady === '1'", timeout: 30)
        XCTAssertTrue(listReady, "Zone A failed to boot")
        _ = try? await page.callAsyncJavaScript(
            "if (window.__settle) await window.__settle(document.body, { includeBody: true, animTimeoutMs: 500 });",
            arguments: [:], in: nil, contentWorld: .page
        )
        let chrome = ["#pane-topbar", "#pane-bottombar", ".imp-wb-omnibox"]
        _ = await waitForRendered(page, chrome + ["#imp-wb-nav-customize"])
        try captureWindowPNG(window, name: "05-embed-before.png")

        var before: [String: CGRect] = [:]
        for selector in chrome {
            before[selector] = await pageRect(page, selector)
            XCTAssertNotNil(before[selector], "\(selector) must be on screen before opening Servers")
        }

        // Open Servers the way a person does: Views menu, then the Servers row.
        _ = try await page.evaluateJavaScript("document.querySelector('#imp-wb-nav-customize')?.click(); true")
        let rowReady = await waitForJS(page, "Boolean(document.querySelector('[data-page-id=\"servers\"] imp-row[data-action=\"nav-open\"]'))", timeout: 10)
        XCTAssertTrue(rowReady, "Views menu must list Servers")
        _ = try await page.evaluateJavaScript("document.querySelector('[data-page-id=\"servers\"] imp-row[data-action=\"nav-open\"]')?.click(); true")
        let embedded = await waitUntil(15) { root.isSwitcherEmbedded || root.zoneBContainer.isHidden }
        XCTAssertTrue(embedded, "Opening Servers did nothing")
        XCTAssertTrue(root.isSwitcherEmbedded, "Servers must open inside Workbench, not full screen")
        XCTAssertFalse(root.zoneBContainer.isHidden)
        guard root.isSwitcherEmbedded else {
            try captureWindowPNG(window, name: "06-embed-servers.png")
            return
        }
        let listShown = await waitForJS(
            zoneA,
            "document.getElementById('imp-root')?.dataset.zoneAView === 'switcher' && Boolean(document.querySelector('[data-testid=\"open-server-\(pairingId)\"]'))",
            timeout: 10
        )
        XCTAssertTrue(listShown, "The embedded view must list the paired server")
        try await Task.sleep(nanoseconds: 600_000_000)
        try captureWindowPNG(window, name: "06-embed-servers.png")

        let listFrame = zoneA.convert(zoneA.bounds, to: nil)
        XCTAssertLessThan(listFrame.height, window.bounds.height - 80, "Servers must not fill the screen")
        for selector in chrome {
            let rect = await pageRect(page, selector)
            let now = try XCTUnwrap(rect, "\(selector) must stay on screen with Servers open")
            let overlap = now.intersection(listFrame)
            XCTAssertTrue(
                overlap.isNull || overlap.width < 1 || overlap.height < 1,
                "Servers \(listFrame) covers \(selector) \(now)"
            )
        }

        // A menu inside the list may use the whole window, then must give the space back.
        _ = try await zoneA.evaluateJavaScript("document.querySelector('[data-testid=\"server-menu-\(pairingId)\"]')?.click(); true")
        let expanded = await waitUntil(5) { root.isSwitcherEmbedFullscreen }
        XCTAssertTrue(expanded, "An open menu must expand the embedded list")
        try await Task.sleep(nanoseconds: 400_000_000)
        try captureWindowPNG(window, name: "07-embed-server-menu.png")
        _ = try await zoneA.evaluateJavaScript("document.querySelector('[data-testid=\"server-menu-\(pairingId)\"]')?.click(); true")
        let shrunk = await waitUntil(5) { root.isSwitcherEmbedded && !root.isSwitcherEmbedFullscreen }
        XCTAssertTrue(shrunk, "Closing the menu must restore the embedded frame")
        XCTAssertEqual(zoneA.convert(zoneA.bounds, to: nil), listFrame)

        // Choosing the server that is already open returns to the same live page.
        _ = try await page.evaluateJavaScript("window.__embedSentinel = 'kept'; true")
        _ = try await zoneA.evaluateJavaScript("document.querySelector('[data-testid=\"open-server-\(pairingId)\"]')?.click(); true")
        let closed = await waitUntil(10) { !root.isSwitcherEmbedded }
        XCTAssertTrue(closed, "Choosing the open server must close the list")
        XCTAssertFalse(root.zoneBContainer.isHidden)
        let hostGone = await waitForJS(page, "window.__embedSentinel === 'kept' && !document.querySelector('.imp-wb-servers-host')", timeout: 5)
        XCTAssertTrue(hostGone, "Workbench must leave its Servers page without reloading")
        try await Task.sleep(nanoseconds: 300_000_000)
        try captureWindowPNG(window, name: "08-embed-closed.png")

        root.instanceManager.destroySlot(pairingId: pairingId)
        try? await WKWebsiteDataStore.remove(forIdentifier: pairingUUID)
    }

    private static func findWebView(in view: UIView) -> WKWebView? {
        if let wv = view as? WKWebView { return wv }
        for sub in view.subviews {
            if let found = findWebView(in: sub) { return found }
        }
        return nil
    }
}
