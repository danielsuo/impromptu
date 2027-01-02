import Foundation
@testable import Impromptu
import ImpromptuIOSCore
import UIKit
import WebKit
import XCTest

private final class TypingNoOpHostHandler: NSObject, WKScriptMessageHandlerWithReply {
    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        replyHandler(["ok": true], nil)
    }
}

private final class TypingNavTracker: NSObject, WKNavigationDelegate, WKUIDelegate {
    private(set) var finished = false
    private(set) var failure: Error?

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        finished = true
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
}

private struct BundledTypingReport: Decodable {
    let hasImpHost: Bool
    let baseHeight: Double
    let width: Double
    let value: String
    let pCount: Int
    let renderedLines: Int
    let height: Double
    let perCharHeights: [Double]
    let wrapLines: Int
    let wrapPCount: Int
    let wrapHasNewline: Bool
    let wrapHeight: Double
    let newlineValue: String
    let newlinePCount: Int
    let newlineLines: Int
    let newlineHeight: Double
    let afterBackspaceHeight: Double
    let retypeValue: String
    let retypePCount: Int
    let afterClearHeight: Double
    let resetValue: String
    let resetPCount: Int
}

/// Regression tests for character-by-character typing inside `<imp-omnibox>` in real iOS
/// `WKWebView` (covering the bundled current `omnibox_markdown.js` editor), plus reconnect reload
/// and server-skew notice behavior.
@MainActor
final class OmniboxTypingRegressionTests: XCTestCase {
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

    private func withBootstrappedWebView<T>(
        html: String,
        body: (WKWebView) async throws -> T
    ) async throws -> T {
        let scene = try await activeWindowScene()
        let prevKey = scene.windows.first(where: \.isKeyWindow)
        let win = UIWindow(windowScene: scene)
        let vc = UIViewController()
        win.rootViewController = vc
        win.makeKeyAndVisible()
        defer {
            win.isHidden = true
            prevKey?.makeKeyAndVisible()
        }

        let origin = "http://127.0.0.1:45125"
        let paired = try NormalizedServerURL.parse(origin, requireExplicitScheme: true)
        let ucc = WKUserContentController()
        ucc.addScriptMessageHandler(
            TypingNoOpHostHandler(),
            contentWorld: .page,
            name: ImpromptuConstants.impHostHandlerName
        )
        let bootstrap = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: "imp-test-typing",
            eventToken: "tok-typing",
            enableOfflineBootGuard: false
        )
        ucc.addUserScript(WKUserScript(
            source: bootstrap,
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))

        let config = WebViewShell.makeConfiguration(
            dataStore: .nonPersistent(),
            userContentController: ucc
        )
        let nav = TypingNavTracker()
        let pinner = PinnedWebViewScrollDelegate()
        let wv = WebViewShell.makeWebView(
            configuration: config,
            surfaceColor: .black,
            navigationDelegate: nav,
            uiDelegate: nav,
            scrollPinner: pinner
        )
        wv.translatesAutoresizingMaskIntoConstraints = true
        // Portrait iPhone 16 Pro width with keyboard-open visible height (874 - 396 = 478).
        wv.frame = CGRect(x: 0, y: 0, width: 402, height: 478)
        vc.view.addSubview(wv)
        defer {
            WebViewShell.teardown(
                wv,
                handlerNames: [ImpromptuConstants.impHostHandlerName],
                scrollPinner: pinner
            )
        }

        wv.loadHTMLString(html, baseURL: URL(string: "\(origin)/")!)
        let deadline = Date().addingTimeInterval(15)
        while !nav.finished && nav.failure == nil && Date() < deadline {
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTAssertNil(nav.failure)
        XCTAssertTrue(nav.finished, "WKWebView failed to finish loading typing fixture")
        return try await body(wv)
    }

    private static let sharedFixtureCSS = """
    * { box-sizing: border-box; }
    html, body { margin: 0; padding: 0; background: #1e2127; color: #dcdfe4; width: 402px; }
    .imp-omnibox-bar {
      display: grid;
      grid-template-columns: 44px minmax(0, 1fr) 92px;
      align-items: end;
      width: 386px;
      margin: 8px;
      padding: 3px 7px;
      border: 1px solid #3e4451;
    }
    .imp-omnibox-input {
      font: 16px/24px ui-monospace, SFMono-Regular, Menlo, monospace;
      min-height: 32px;
      max-height: 168px;
      padding: 4px 0;
      overflow-y: auto;
      white-space: pre-wrap;
      overflow-wrap: break-word;
      outline: none;
    }
    .imp-omnibox-input p, .imp-omnibox-input ul { margin: 0; padding: 0; }
    .imp-omnibox-input p + p { margin-top: 2px; }
    """

    private static let lineCountHelperJS = """
    const countTextLines = (root) => {
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
      const tops = [];
      let n;
      while ((n = walker.nextNode())) {
        if (!n.data.length) continue;
        const r = document.createRange();
        r.selectNodeContents(n);
        for (const rect of r.getClientRects()) {
          if (rect.height <= 0) continue;
          const t = Math.round(rect.top);
          if (!tops.some((prev) => Math.abs(prev - t) <= 2)) tops.push(t);
        }
      }
      return tops.length;
    };
    const setCaret = (node, off) => {
      const s = window.getSelection();
      const r = document.createRange();
      r.setStart(node, off);
      r.collapse(true);
      s.removeAllRanges();
      s.addRange(r);
    };
    """

    /// Verifies the actual shipped `ui/components/dist/omnibox_markdown.js` editor stays
    /// single-line on `"hello world"`, wraps long sentences up to the max-height cap, handles
    /// explicit `insertNewline`, and resets cleanly on backspace and clear with the bootstrap
    /// script active.
    func testBundledCurrentOmniboxMarkdownTypingWrapNewlineAndReset() async throws {
        let root = try XCTUnwrap(
            Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true)
        )
        let modURL = root.appendingPathComponent("ui/components/dist/omnibox_markdown.js")
        let modData = try Data(contentsOf: modURL)
        let modB64 = modData.base64EncodedString()

        let html = """
        <!doctype html>
        <html lang="en">
        <head>
          <meta charset="utf-8">
          <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
          <style>\(Self.sharedFixtureCSS)</style>
        </head>
        <body>
          <div class="imp-omnibox-bar">
            <button type="button" aria-label="Attach">+</button>
            <div id="inp" class="imp-omnibox-input" role="textbox" aria-multiline="true"></div>
            <button type="button" aria-label="Send">Send</button>
          </div>
          <script type="module">
            const bytes = Uint8Array.from(atob('\(modB64)'), (c) => c.charCodeAt(0));
            const blobUrl = URL.createObjectURL(new Blob([bytes], { type: 'text/javascript' }));
            const mod = await import(blobUrl);
            URL.revokeObjectURL(blobUrl);
            const inp = document.getElementById('inp');
            const ctrl = mod.attachOmniboxMarkdownEditor(inp, {
              allowQuote: () => false,
              isMac: () => true,
              onChange: () => {},
              onUserEdit: () => {},
            });
            ctrl.bindSignal(new AbortController().signal);
            window.__ctrl = ctrl;
          </script>
        </body>
        </html>
        """

        let report = try await withBootstrappedWebView(html: html) { wv in
            let deadline = Date().addingTimeInterval(10)
            var ready = false
            while Date() < deadline {
                if (try? await wv.evaluateJavaScript("Boolean(window.__ctrl)") as? Bool) == true {
                    ready = true
                    break
                }
                try await Task.sleep(nanoseconds: 50_000_000)
            }
            XCTAssertTrue(ready, "bundled omnibox_markdown.js failed to attach")

            let raw = try await wv.callAsyncJavaScript("""
            \(Self.lineCountHelperJS)
            const ctrl = window.__ctrl;
            const inp = ctrl.element;
            const clear = () => {
              ctrl.setValue('');
              inp.focus();
              setCaret(inp, 0);
            };

            clear();
            const baseHeight = Math.round(inp.getBoundingClientRect().height);
            const perCharHeights = [];
            for (const ch of 'hello world') {
              document.execCommand('insertText', false, ch);
              perCharHeights.push(Math.round(inp.getBoundingClientRect().height));
            }
            const rect = inp.getBoundingClientRect();
            const value = ctrl.getValue();
            const pCount = inp.querySelectorAll('p').length;
            const renderedLines = countTextLines(inp);

            clear();
            const longText = 'The quick brown fox jumps over the lazy dog and wraps cleanly across many lines '.repeat(4).trim();
            document.execCommand('insertText', false, longText);
            const wrapLines = countTextLines(inp);
            const wrapPCount = inp.querySelectorAll('p').length;
            const wrapHasNewline = ctrl.getValue().includes('\\n');
            const wrapHeight = Math.round(inp.getBoundingClientRect().height);

            clear();
            for (const ch of 'line1') document.execCommand('insertText', false, ch);
            ctrl.insertNewline(new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, cancelable: true }));
            for (const ch of 'line2') document.execCommand('insertText', false, ch);
            const newlineValue = ctrl.getValue();
            const newlinePCount = inp.querySelectorAll('p').length;
            const newlineLines = countTextLines(inp);
            const newlineHeight = Math.round(inp.getBoundingClientRect().height);

            for (let i = 0; i < 16; i += 1) document.execCommand('delete', false);
            const afterBackspaceHeight = Math.round(inp.getBoundingClientRect().height);
            for (const ch of 'again') document.execCommand('insertText', false, ch);
            const retypeValue = ctrl.getValue();
            const retypePCount = inp.querySelectorAll('p').length;

            clear();
            const afterClearHeight = Math.round(inp.getBoundingClientRect().height);
            for (const ch of 'reset') document.execCommand('insertText', false, ch);
            const resetValue = ctrl.getValue();
            const resetPCount = inp.querySelectorAll('p').length;

            return JSON.stringify({
              hasImpHost: Boolean(window.ImpHost),
              baseHeight,
              width: Math.round(rect.width),
              value,
              pCount,
              renderedLines,
              height: Math.round(rect.height),
              perCharHeights,
              wrapLines,
              wrapPCount,
              wrapHasNewline,
              wrapHeight,
              newlineValue,
              newlinePCount,
              newlineLines,
              newlineHeight,
              afterBackspaceHeight,
              retypeValue,
              retypePCount,
              afterClearHeight,
              resetValue,
              resetPCount,
            });
            """, contentWorld: .page)
            let json = try XCTUnwrap(raw as? String)
            return try JSONDecoder().decode(BundledTypingReport.self, from: Data(json.utf8))
        }

        XCTAssertTrue(report.hasImpHost)
        XCTAssertGreaterThanOrEqual(report.width, 150)
        XCTAssertEqual(report.value, "hello world")
        XCTAssertFalse(report.value.contains("\n"))
        XCTAssertEqual(report.pCount, 1)
        XCTAssertEqual(report.renderedLines, 1)
        XCTAssertEqual(report.height, report.baseHeight, accuracy: 1)
        XCTAssertEqual(Set(report.perCharHeights), [report.baseHeight])

        XCTAssertGreaterThan(report.wrapLines, 2)
        XCTAssertEqual(report.wrapPCount, 1)
        XCTAssertFalse(report.wrapHasNewline)
        XCTAssertGreaterThan(report.wrapHeight, report.baseHeight)
        XCTAssertLessThanOrEqual(report.wrapHeight, 168)

        XCTAssertEqual(report.newlineValue, "line1\nline2")
        XCTAssertEqual(report.newlinePCount, 2)
        XCTAssertEqual(report.newlineLines, 2)
        XCTAssertGreaterThan(report.newlineHeight, report.baseHeight)

        XCTAssertEqual(report.afterBackspaceHeight, report.baseHeight, accuracy: 1)
        XCTAssertEqual(report.retypeValue, "again")
        XCTAssertEqual(report.retypePCount, 1)

        XCTAssertEqual(report.afterClearHeight, report.baseHeight, accuracy: 1)
        XCTAssertEqual(report.resetValue, "reset")
        XCTAssertEqual(report.resetPCount, 1)
    }

    func testReconnectReloadPolicyAndServerVersionSkew() async throws {
        // 1. Reconnect/resume reload policy: reload on version bump or stale cached shell,
        //    never reload-loop an already-online slot waiting to re-warm on the same ui_version.
        XCTAssertTrue(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: "4d90f301de6b5479",
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: false,
            needsRewarm: false
        ))
        XCTAssertTrue(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: "4d90f301de6b5479",
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: true,
            needsRewarm: true
        ))
        XCTAssertTrue(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: "290ce63327bbdc7a",
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: true,
            needsRewarm: true
        ))
        XCTAssertTrue(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: nil,
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: true,
            needsRewarm: true
        ))
        XCTAssertFalse(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: "290ce63327bbdc7a",
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: false,
            needsRewarm: true
        ))
        XCTAssertFalse(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: "290ce63327bbdc7a",
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: false,
            needsRewarm: false
        ))
        XCTAssertFalse(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: "",
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: false,
            needsRewarm: false
        ))
        XCTAssertFalse(InstanceViewManager.shouldReloadOnReconnect(
            loadedUIVersion: nil,
            targetUIVersion: "290ce63327bbdc7a",
            loadedFromCachedShell: false,
            needsRewarm: false
        ))

        // 2. Outdated server notice formatting & boundary cases.
        for ignored in [nil, "", "   ", "0.0.0", "v0.0.0", "test", "0.0.2693", "v0.0.2693", "0.0.2703", "0.0.2707", "0.9.0", "1.0.0"] {
            XCTAssertNil(
                ProtocolCompatibility.outdatedServerNotice(serverVersion: ignored),
                "expected no notice for \(String(describing: ignored))"
            )
        }
        XCTAssertEqual(
            ProtocolCompatibility.outdatedServerNotice(serverVersion: "0.0.2490"),
            "Server v0.0.2490 · update to v0.0.2693+"
        )
        XCTAssertEqual(
            ProtocolCompatibility.outdatedServerNotice(serverVersion: " v0.0.2679 "),
            "Server v0.0.2679 · update to v0.0.2693+"
        )
        XCTAssertEqual(
            ProtocolCompatibility.outdatedServerNotice(serverVersion: "0.0.2692"),
            "Server v0.0.2692 · update to v0.0.2693+"
        )

        // 3. StaticUiHost -> /stores/default probe preserves server_version and ui_version.
        let uiHello = """
        {"service":"impromptu","role":"ui","protocol_version":2,"min_protocol_version":1,"ui_version":"4d90f301de6b5479","asset_manifest_hash":"4d90f301de6b5479","base_path":"","stores":[{"id":"default","url":"/stores/default","proxied":true}]}
        """
        let storeHello = """
        {"service":"impromptu","role":"store","instance_id":"inst_72e7b323786c731686144385","display_name":"Mac","protocol_version":2,"min_protocol_version":1,"server_version":"0.0.2490","store_api_prefix":"/api/v1","ui_version":"none","asset_manifest_hash":"none","schema_version":12,"min_client_schema":1,"base_path":"/stores/default","auth_modes":["bearer_token"],"capabilities":["store.http_v1"],"limits":{"max_blob_bytes":2097152,"sse_max_gap":2000},"push":{"enabled":false,"modes":[],"webpush_vapid_pubkey":null},"oidc":null}
        """
        let transport = StubDiscoveryTransport(responses: [
            "/.well-known/impromptu": uiHello,
            "/stores/default/.well-known/impromptu": storeHello,
        ])
        let client = ImpromptuAPIClient(transport: transport)
        let probe = await client.probeServer(rawBaseURL: "https://mac.tail1234.ts.net")
        guard case let .ok(_, handshake) = probe else {
            XCTFail("expected .ok probe, got \(probe)")
            return
        }
        XCTAssertEqual(handshake.uiVersion, "4d90f301de6b5479")
        XCTAssertEqual(handshake.serverVersion, "0.0.2490")
        XCTAssertEqual(handshake.cached.serverVersion, "0.0.2490")
        XCTAssertEqual(handshake.toJSONValue().objectValue?["server_version"], .string("0.0.2490"))

        // Empty/non-string informational server_version does not block discovery.
        let nonStringHello = storeHello.replacingOccurrences(of: "\"0.0.2490\"", with: "123")
        let parsedNonString = try DiscoveryHandshake.parse(data: Data(nonStringHello.utf8)).get()
        XCTAssertNil(parsedNonString.serverVersion)
        XCTAssertNil(parsedNonString.toJSONValue().objectValue?["server_version"])
        XCTAssertNil(parsedNonString.cached.toJSONValue().objectValue?["server_version"])

        // 4. InstanceRegistry round-trip & PairingCoordinator.saveRegistry preservation.
        let pairingId = "11111111-2222-4333-8444-555555555555"
        let saved = SavedInstance(
            pairingId: pairingId,
            instanceId: handshake.instanceId,
            baseURL: "https://mac.tail1234.ts.net",
            handshake: handshake.cached
        )
        let reg = InstanceRegistry(activePairingId: pairingId, instances: [saved])
        let encoded = try reg.encodeData()
        let decoded = try InstanceRegistry.decode(data: encoded)
        XCTAssertEqual(decoded.instance(forPairingId: pairingId)?.handshake.serverVersion, "0.0.2490")

        let invalidJSON = try XCTUnwrap(String(data: encoded, encoding: .utf8))
            .replacingOccurrences(of: "\"0.0.2490\"", with: "\"   \"")
        XCTAssertThrowsError(try InstanceRegistry.decode(data: Data(invalidJSON.utf8)))

        let regStore = try InMemoryRegistryStore()
        try regStore.save(reg)
        let coordinator = PairingCoordinator(
            apiClient: client,
            credentialStore: InMemoryCredentialStore(),
            registryStore: regStore,
            partitionManager: NoOpPartitionManager()
        )
        var strippedSameUI = reg
        strippedSameUI.instances[0].handshake.serverVersion = nil
        let preserved = try await coordinator.saveRegistry(strippedSameUI)
        XCTAssertEqual(preserved.instance(forPairingId: pairingId)?.handshake.serverVersion, "0.0.2490")

        var strippedNewUI = strippedSameUI
        strippedNewUI.instances[0].handshake.uiVersion = "290ce63327bbdc7a"
        let cleared = try await coordinator.saveRegistry(strippedNewUI)
        XCTAssertNil(cleared.instance(forPairingId: pairingId)?.handshake.serverVersion)

        // 5. RootViewController banner visibility & per-(pairingId, serverVersion) dismissal.
        XCTAssertNil(RootViewController.serverSkewBanner(
            isZoneBVisible: false,
            pairingId: pairingId,
            serverVersion: "0.0.2490",
            dismissedKeys: []
        ))
        let banner = try XCTUnwrap(RootViewController.serverSkewBanner(
            isZoneBVisible: true,
            pairingId: pairingId.uppercased(),
            serverVersion: "0.0.2490",
            dismissedKeys: []
        ))
        XCTAssertEqual(banner.key, "\(pairingId)|0.0.2490")
        XCTAssertEqual(banner.text, "Server v0.0.2490 · update to v0.0.2693+")
        // Must fit on one line without ellipsis inside a 375pt iPhone pill (16pt outer margins,
        // 14+8pt inner margins, 8pt spacing, ~24pt dismiss button -> ~289pt label budget).
        let labelWidth = (banner.text as NSString).size(
            withAttributes: [.font: UIFont.systemFont(ofSize: 13, weight: .medium)]
        ).width
        XCTAssertLessThanOrEqual(labelWidth, 285, "banner text would truncate on narrow iPhones: \(labelWidth)pt")
        XCTAssertNil(RootViewController.serverSkewBanner(
            isZoneBVisible: true,
            pairingId: pairingId,
            serverVersion: "0.0.2490",
            dismissedKeys: [banner.key]
        ))
        XCTAssertNotNil(RootViewController.serverSkewBanner(
            isZoneBVisible: true,
            pairingId: pairingId,
            serverVersion: "0.0.2679",
            dismissedKeys: [banner.key]
        ))
        XCTAssertNil(RootViewController.serverSkewBanner(
            isZoneBVisible: true,
            pairingId: pairingId,
            serverVersion: "0.0.2707",
            dismissedKeys: []
        ))
    }
}

private struct StubDiscoveryTransport: HTTPTransport {
    let responses: [String: String]

    func send(_ request: HTTPRequest) async throws -> HTTPResponse {
        guard let body = responses[request.url.path] else {
            return HTTPResponse(statusCode: 404)
        }
        return HTTPResponse(
            statusCode: 200,
            headers: ["content-type": "application/json"],
            body: Data(body.utf8)
        )
    }
}

private struct NoOpPartitionManager: WebDataPartitionManaging {
    func detachAndDeallocateWebView(pairingId: String) async {}
    func clearHTTPCache(uuid: UUID) async {}
    func removeDataStore(uuid: UUID) async throws {}
    func removeAllWebsiteData(uuid: UUID) async {}
}
