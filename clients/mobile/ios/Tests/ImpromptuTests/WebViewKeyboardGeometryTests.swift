import Foundation
@testable import Impromptu
import ImpromptuIOSCore
import UIKit
import WebKit
import XCTest

private final class NoOpImpHostHandler: NSObject, WKScriptMessageHandlerWithReply {
    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        replyHandler(["ok": true], nil)
    }
}

private final class NavigationTracker: NSObject, WKNavigationDelegate, WKUIDelegate {
    private(set) var activeNavigation: WKNavigation?
    private(set) var finished = false
    private(set) var failure: Error?
    private(set) var terminated = false

    var stateDescription: String {
        "finished=\(finished) terminated=\(terminated) failure=\(failure?.localizedDescription ?? "none")"
    }

    func begin(_ navigation: WKNavigation?) {
        activeNavigation = navigation
        finished = false
        failure = nil
        terminated = false
    }

    private func matches(_ navigation: WKNavigation?) -> Bool {
        activeNavigation == nil || navigation === activeNavigation
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard matches(navigation) else { return }
        finished = true
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        guard matches(navigation) else { return }
        failure = error
    }

    func webView(
        _ webView: WKWebView,
        didFailProvisionalNavigation navigation: WKNavigation!,
        withError error: Error
    ) {
        guard matches(navigation) else { return }
        failure = error
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        terminated = true
    }
}

private final class OnceContinuation<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<T, Never>?

    init(_ continuation: CheckedContinuation<T, Never>) {
        self.continuation = continuation
    }

    func resume(_ value: T) {
        lock.lock()
        let pending = continuation
        continuation = nil
        lock.unlock()
        pending?.resume(returning: value)
    }
}

/// Serves real Impromptu `ui-bundle` assets from `Bundle.main` over a custom scheme so
/// `WKWebView` loads the exact shipped CSS and ES modules without opening a network socket.
private final class BundledUISchemeHandler: NSObject, WKURLSchemeHandler {
    static let scheme = "imp-test"
    private let bundleRoot: URL
    private(set) var missingPaths: [String] = []

    init(bundleRoot: URL) {
        self.bundleRoot = bundleRoot.standardizedFileURL
    }

    func resetMissingPaths() {
        missingPaths.removeAll()
    }

    func webView(_ webView: WKWebView, start urlSchemeTask: WKURLSchemeTask) {
        guard let url = urlSchemeTask.request.url else {
            urlSchemeTask.didFailWithError(URLError(.badURL))
            return
        }
        let rel = url.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard let fileURL = resolve(relativePath: rel),
              let data = try? Data(contentsOf: fileURL) else {
            missingPaths.append(rel)
            urlSchemeTask.didFailWithError(URLError(.fileDoesNotExist))
            return
        }
        let mime: String
        switch fileURL.pathExtension.lowercased() {
        case "css": mime = "text/css; charset=utf-8"
        case "js", "mjs": mime = "text/javascript; charset=utf-8"
        case "html": mime = "text/html; charset=utf-8"
        case "json": mime = "application/json; charset=utf-8"
        case "svg": mime = "image/svg+xml"
        default: mime = "application/octet-stream"
        }
        let response = HTTPURLResponse(
            url: url,
            statusCode: 200,
            httpVersion: "HTTP/1.1",
            headerFields: [
                "Content-Type": mime,
                "Content-Length": "\(data.count)",
                "Access-Control-Allow-Origin": "*",
                "Cache-Control": "no-store",
            ]
        )!
        urlSchemeTask.didReceive(response)
        urlSchemeTask.didReceive(data)
        urlSchemeTask.didFinish()
    }

    func webView(_ webView: WKWebView, stop urlSchemeTask: WKURLSchemeTask) {}

    private func resolve(relativePath: String) -> URL? {
        guard !relativePath.isEmpty, !relativePath.contains("..") else { return nil }
        var candidates: [String] = []
        if relativePath.hasPrefix("ui/components/") && relativePath.hasSuffix(".js") {
            let tail = String(relativePath.dropFirst("ui/components/".count))
            candidates.append("ui/components/dist/\(tail)")
        } else if relativePath.hasPrefix("ui/core/") && relativePath.hasSuffix(".js") {
            let tail = String(relativePath.dropFirst("ui/core/".count))
            candidates.append("ui/core/dist/\(tail)")
        } else if relativePath.hasPrefix("ui/theme/") && relativePath.hasSuffix(".js") {
            let tail = String(relativePath.dropFirst("ui/theme/".count))
            candidates.append("ui/theme/dist/\(tail)")
        }
        candidates.append(relativePath)
        let rootPrefix = bundleRoot.path.hasSuffix("/") ? bundleRoot.path : bundleRoot.path + "/"
        for candidate in candidates {
            let resolved = bundleRoot.appendingPathComponent(candidate).standardizedFileURL
            if resolved.path.hasPrefix(rootPrefix),
               FileManager.default.fileExists(atPath: resolved.path) {
                return resolved
            }
        }
        return nil
    }
}

private struct BoxRect: Decodable, Equatable {
    let top: Double
    let height: Double
    let bottom: Double
}

private struct ProbeFallback: Decodable {
    let loadToken: Int?
    let errors: [String]?
}

private struct GeometrySnapshot: Decodable {
    let loadToken: Int
    let ready: Bool
    let hasImpHost: Bool
    let errors: [String]
    let innerHeight: Double
    let dvh: Double
    let vvHeight: Double
    let vvOffsetTop: Double
    let scrollY: Double
    let envTop: Double
    let envBottom: Double
    let rootInsetTop: String
    let rootInsetBottom: String
    let rootInsetKb: String
    let hostKbAttr: String?
    let shellInsetKb: String
    let kbOpen: Bool
    let inputFontSize: Double
    let topbar: BoxRect
    let topbarInner: BoxRect
    let main: BoxRect
    let bottombar: BoxRect
    let input: BoxRect
}

@MainActor
private final class WorkbenchHarness {
    let window: UIWindow
    let viewController: UIViewController
    let webView: WKWebView
    let bottomConstraint: NSLayoutConstraint
    let scrollPinner: PinnedWebViewScrollDelegate
    let delegate = NavigationTracker()
    let schemeHandler: BundledUISchemeHandler
    let handler = NoOpImpHostHandler()
    let eventChannel = "__imp_test_ev"
    let eventToken = "imp_test_tok"
    let previousKeyWindow: UIWindow?
    private(set) var currentLoadToken = 0

    private static let snapshotScript = """
    window.__snap
      ? JSON.stringify(window.__snap())
      : JSON.stringify({
          ready: false,
          loadToken: typeof window.__loadToken === 'number' ? window.__loadToken : null,
          readyState: document.readyState,
          url: document.URL,
          errors: window.__errs || []
        })
    """

    init(
        scene: UIWindowScene,
        bundleRoot: URL
    ) throws {
        previousKeyWindow = scene.windows.first(where: { $0.isKeyWindow })
        let window = UIWindow(windowScene: scene)
        let vc = UIViewController()
        vc.view.backgroundColor = .black
        window.rootViewController = vc
        window.makeKeyAndVisible()
        vc.view.layoutIfNeeded()
        if vc.view.safeAreaInsets.top == 0 {
            vc.additionalSafeAreaInsets = UIEdgeInsets(top: 59, left: 0, bottom: 34, right: 0)
            vc.view.layoutIfNeeded()
        }

        let paired = try NormalizedServerURL.parse("http://127.0.0.1:45123", requireExplicitScheme: true)
        let ucc = WKUserContentController()
        ucc.addScriptMessageHandler(handler, contentWorld: .page, name: ImpromptuConstants.impHostHandlerName)
        let sa = vc.view.safeAreaInsets
        let initial = SafeInsets(
            top: Double(sa.top),
            right: Double(sa.right),
            bottom: Double(sa.bottom),
            left: Double(sa.left),
            keyboard: 0
        ).forNativelyResizedViewport()
        let bootstrap = ImpHostScripts.makeBootstrapScript(
            pairedServer: paired,
            eventChannel: eventChannel,
            eventToken: eventToken,
            initialInsets: initial,
            enableOfflineBootGuard: false
        )
        ucc.addUserScript(WKUserScript(source: bootstrap, injectionTime: .atDocumentStart, forMainFrameOnly: true))

        let config = WebViewShell.makeConfiguration(
            dataStore: .nonPersistent(),
            userContentController: ucc
        )
        let schemeHandler = BundledUISchemeHandler(bundleRoot: bundleRoot)
        config.setURLSchemeHandler(schemeHandler, forURLScheme: BundledUISchemeHandler.scheme)

        let pinner = PinnedWebViewScrollDelegate()
        let wv = WebViewShell.makeWebView(
            configuration: config,
            surfaceColor: .black,
            navigationDelegate: delegate,
            uiDelegate: delegate,
            scrollPinner: pinner
        )
        vc.view.addSubview(wv)
        let bottomC = wv.bottomAnchor.constraint(equalTo: vc.view.bottomAnchor)
        NSLayoutConstraint.activate([
            wv.topAnchor.constraint(equalTo: vc.view.topAnchor),
            wv.leadingAnchor.constraint(equalTo: vc.view.leadingAnchor),
            wv.trailingAnchor.constraint(equalTo: vc.view.trailingAnchor),
            bottomC,
        ])
        vc.view.layoutIfNeeded()

        self.window = window
        self.viewController = vc
        self.webView = wv
        self.bottomConstraint = bottomC
        self.scrollPinner = pinner
        self.schemeHandler = schemeHandler
    }

    var hostHeight: Double { Double(viewController.view.bounds.height) }
    var safeArea: UIEdgeInsets { viewController.view.safeAreaInsets }

    /// Hides the shared window without deinitializing it so iOS 26/27 does not tear down
    /// idle window state machines or churn WebContentExtension processes between tests.
    func hide() {
        WebViewShell.applyKeyboardOverlap(
            0,
            to: webView,
            bottomConstraint: bottomConstraint,
            layoutHost: viewController.view
        )
        webView.resetKeyboardScrollOffsetIfUnzoomed()
        window.isHidden = true
        previousKeyWindow?.makeKeyAndVisible()
    }

    /// Loads a fresh fixture document and waits for `didFinish` before evaluating JavaScript,
    /// avoiding unbounded WebKit IPC stalls during provisional navigation on cold Simulators.
    func load(legacyServerListener: Bool) async throws {
        window.isHidden = false
        window.makeKeyAndVisible()
        viewController.view.layoutIfNeeded()
        WebViewShell.applyKeyboardOverlap(
            0,
            to: webView,
            bottomConstraint: bottomConstraint,
            layoutHost: viewController.view
        )
        webView.resetKeyboardScrollOffsetIfUnzoomed()

        var lastDetail = "<none>"
        for attempt in 1...2 {
            currentLoadToken += 1
            let token = currentLoadToken
            schemeHandler.resetMissingPaths()
            webView.stopLoading()
            let html = Self.makeHTML(legacyServerListener: legacyServerListener, loadToken: token)
            delegate.begin(webView.loadHTMLString(html, baseURL: URL(string: "http://127.0.0.1:45123/")!))

            let navDeadline = Date().addingTimeInterval(15)
            while Date() < navDeadline && !delegate.finished && !delegate.terminated {
                if let error = delegate.failure {
                    XCTFail("Workbench fixture navigation failed (attempt \(attempt)): \(error)")
                    throw error
                }
                try await Task.sleep(nanoseconds: 50_000_000)
            }
            guard delegate.finished else {
                lastDetail = "attempt=\(attempt) nav=\(delegate.stateDescription) missing=\(schemeHandler.missingPaths)"
                continue
            }

            let readyDeadline = Date().addingTimeInterval(15)
            while Date() < readyDeadline && !delegate.terminated {
                switch await evaluateJavaScriptString(Self.snapshotScript, timeoutSeconds: 5) {
                case .success(let json):
                    lastDetail = "attempt=\(attempt) snap=\(json) nav=\(delegate.stateDescription) missing=\(schemeHandler.missingPaths)"
                    if let data = json.data(using: .utf8) {
                        if let snap = try? JSONDecoder().decode(GeometrySnapshot.self, from: data),
                           snap.loadToken == token {
                            if !snap.errors.isEmpty {
                                XCTFail("Workbench fixture reported JS/resource errors: \(snap.errors)")
                                throw URLError(.cannotParseResponse)
                            }
                            if snap.ready {
                                return
                            }
                        } else if let fallback = try? JSONDecoder().decode(ProbeFallback.self, from: data),
                                  fallback.loadToken == token,
                                  let errors = fallback.errors,
                                  !errors.isEmpty {
                            XCTFail("Workbench fixture reported JS/resource errors: \(errors)")
                            throw URLError(.cannotParseResponse)
                        }
                    }
                case .failure(let error):
                    lastDetail = "attempt=\(attempt) evalError=\(error.localizedDescription) nav=\(delegate.stateDescription) missing=\(schemeHandler.missingPaths)"
                }
                try await Task.sleep(nanoseconds: 50_000_000)
            }
        }
        XCTFail("Timed out loading workbench fixture (legacy=\(legacyServerListener)). \(lastDetail)")
        throw URLError(.timedOut)
    }

    func rawInsets(keyboard: Double) -> SafeInsets {
        let sa = safeArea
        return SafeInsets(
            top: Double(sa.top),
            right: Double(sa.right),
            bottom: Double(sa.bottom),
            left: Double(sa.left),
            keyboard: keyboard
        )
    }

    func emitNativelyResizedInsets(keyboard: Double) async throws {
        let webInsets = rawInsets(keyboard: keyboard).forNativelyResizedViewport()
        let payload = webInsets.toEventJSONValue(hostHeight: hostHeight).toFoundation()
        let script = """
        window.dispatchEvent(new CustomEvent(channel, { detail: { token: token, kind: 'insets', payload: payload } }));
        """
        _ = try await webView.callAsyncJavaScript(
            script,
            arguments: [
                "channel": eventChannel,
                "token": eventToken,
                "payload": payload,
            ],
            contentWorld: .page
        )
    }

    @discardableResult
    func applyKeyboard(
        _ overlap: Double,
        allowObscuredContentInsets: Bool = true,
        emitBeforeResize: Bool = false
    ) async throws -> CGFloat {
        if emitBeforeResize {
            try await emitNativelyResizedInsets(keyboard: overlap)
        }
        let clamped = WebViewShell.applyKeyboardOverlap(
            CGFloat(overlap),
            to: webView,
            bottomConstraint: bottomConstraint,
            layoutHost: viewController.view,
            allowObscuredContentInsets: allowObscuredContentInsets
        )
        webView.resetKeyboardScrollOffsetIfUnzoomed()
        try await emitNativelyResizedInsets(keyboard: overlap)
        return clamped
    }

    private func evaluateJavaScriptString(
        _ script: String,
        timeoutSeconds: TimeInterval = 5
    ) async -> Result<String, Error> {
        await withCheckedContinuation { continuation in
            let once = OnceContinuation(continuation)
            let timer = DispatchWorkItem {
                once.resume(.failure(URLError(.timedOut)))
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + timeoutSeconds, execute: timer)
            webView.evaluateJavaScript(script) { value, error in
                timer.cancel()
                if let error {
                    once.resume(.failure(error))
                } else if let text = value as? String {
                    once.resume(.success(text))
                } else {
                    once.resume(.failure(URLError(.cannotParseResponse)))
                }
            }
        }
    }

    func waitForSnapshot(
        timeoutSeconds: TimeInterval = 20,
        description: String,
        matching predicate: (GeometrySnapshot) -> Bool
    ) async throws -> GeometrySnapshot {
        let deadline = Date().addingTimeInterval(timeoutSeconds)
        let expectedToken = currentLoadToken
        var lastRaw = "<none>"
        while Date() < deadline {
            switch await evaluateJavaScriptString(Self.snapshotScript, timeoutSeconds: 5) {
            case .success(let json):
                lastRaw = json
                if let data = json.data(using: .utf8),
                   let snap = try? JSONDecoder().decode(GeometrySnapshot.self, from: data),
                   snap.loadToken == expectedToken,
                   snap.ready,
                   predicate(snap) {
                    return snap
                }
            case .failure(let error):
                lastRaw = "<evalError: \(error.localizedDescription)>"
            }
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        XCTFail(
            "Timed out waiting for \(description). Last snapshot: \(lastRaw) "
                + "nav=\(delegate.stateDescription) missing=\(schemeHandler.missingPaths)"
        )
        throw URLError(.timedOut)
    }

    func waitFrames(_ count: Int = 3) async throws {
        let script = """
        for (let i = 0; i < count; i += 1) {
          await new Promise((r) => requestAnimationFrame(() => r()));
        }
        """
        _ = try await webView.callAsyncJavaScript(script, arguments: ["count": count], contentWorld: .page)
    }

    private static func makeHTML(legacyServerListener: Bool, loadToken: Int) -> String {
        let base = "\(BundledUISchemeHandler.scheme)://bundle"
        let legacyFlag = legacyServerListener ? "true" : "false"
        return """
        <!doctype html>
        <html lang="en" dir="ltr" data-theme="terminal-one-dark" data-scheme="dark">
        <head>
          <meta charset="utf-8">
          <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content">
          <meta name="color-scheme" content="dark">
          <link rel="stylesheet" href="\(base)/ui/dist/theme.css">
          <link rel="stylesheet" href="\(base)/ui/dist/boot.css">
          <link rel="stylesheet" href="\(base)/ui/components/shell.css">
          <link rel="stylesheet" href="\(base)/ui/components/pane.css">
          <link rel="stylesheet" href="\(base)/ui/components/omnibox.css">
          <link rel="stylesheet" href="\(base)/plugins/workbench/ui/shell.css">
          <link rel="stylesheet" href="\(base)/plugins/workbench/ui/topbar.css">
          <link rel="stylesheet" href="\(base)/plugins/workbench/ui/bottombar.css">
          <link rel="stylesheet" href="\(base)/plugins/workbench/ui/omnibox.css">
          <style>
            @layer widgets {
              #feed { block-size: 100%; overflow-y: auto; overscroll-behavior: contain; padding: 12px 16px; box-sizing: border-box; }
              .msg { padding: 10px 12px; margin-block-end: 8px; }
              #topbar-inner { min-block-size: 44px; padding: 4px 12px; }
              #nav-row { display: flex; justify-content: space-around; align-items: center; min-block-size: 44px; }
              #env-probe { position: fixed; top: 0; left: 0; width: 0; height: 0; padding-top: env(safe-area-inset-top, 0px); padding-bottom: env(safe-area-inset-bottom, 0px); visibility: hidden; pointer-events: none; }
              #dvh-probe { position: fixed; top: 0; left: 0; width: 0; height: 100dvh; visibility: hidden; pointer-events: none; }
            }
          </style>
          <script>
            window.__loadToken = \(loadToken);
            window.__errs = [];
            window.addEventListener('error', (e) => {
              window.__errs.push(String(e.message || (e.target && (e.target.src || e.target.href)) || e));
            }, true);
            window.addEventListener('unhandledrejection', (e) => {
              window.__errs.push('rej:' + String(e.reason));
            });
          </script>
        </head>
        <body>
          <div id="env-probe"></div>
          <div id="dvh-probe"></div>
          <div id="imp-root" data-imp-shell="mvp">
            <imp-shell id="shell" data-widget="workbench.shell">
              <imp-pane id="pane-topbar" slot="topbar" data-slot="topbar" widget="workbench.topbar" chrome="none">
                <div id="topbar-inner" class="imp-wb-topbar"><span>#general</span></div>
              </imp-pane>
              <imp-pane id="pane-rail" slot="rail" data-slot="rail" widget="workbench.rail" chrome="none" hidden></imp-pane>
              <div id="pane-main" slot="main" data-slot="main" class="imp-wb-views">
                <div id="feed"></div>
              </div>
              <imp-pane id="pane-bottombar" slot="bottombar" data-slot="bottombar" widget="workbench.bottombar" chrome="none">
                <div class="imp-wb-bottombar" data-widget="workbench.bottombar" data-nav-mode="bottom" data-kb-open="false">
                  <div data-part="omnibox-host">
                    <div class="imp-wb-omnibox">
                      <imp-omnibox id="omnibox" placeholder="Message #general"></imp-omnibox>
                    </div>
                  </div>
                  <nav id="nav-row" class="imp-wb-nav" data-part="nav" data-orientation="horizontal">
                    <span>Chat</span><span>Tasks</span><span>Views</span><span>Settings</span>
                  </nav>
                </div>
              </imp-pane>
            </imp-shell>
          </div>
          <script type="module">
            import '\(base)/ui/components/shell.js';
            import '\(base)/ui/components/pane.js';
            import '\(base)/ui/components/omnibox.js';

            const feed = document.getElementById('feed');
            for (let i = 1; i <= 40; i += 1) {
              const d = document.createElement('div');
              d.className = 'msg';
              d.textContent = 'Message ' + i;
              feed.appendChild(d);
            }
            await Promise.all([
              customElements.whenDefined('imp-shell'),
              customElements.whenDefined('imp-pane'),
              customElements.whenDefined('imp-omnibox'),
            ]);
            const shell = document.getElementById('shell');
            const omni = document.getElementById('omnibox');
            const input = omni.inputElement || omni.querySelector('[contenteditable], textarea, input');
            if (\(legacyFlag) && window.ImpHost && window.ImpHost.insets) {
              // Mirrors pre-v0.0.2671 ios_shell_warm.ts writing :root --imp-inset-kb from ImpHost.insets.
              const applyLegacy = (ins) => {
                const rawAttr = Number(document.documentElement.getAttribute('data-imp-host-kb'));
                const kb = Number.isFinite(rawAttr) && rawAttr > 0 ? rawAttr : (ins.keyboard || 0);
                document.documentElement.style.setProperty('--imp-inset-kb', kb + 'px');
                if (typeof shell.measure === 'function') shell.measure();
              };
              applyLegacy(window.ImpHost.insets.get());
              window.ImpHost.insets.onChange(applyLegacy);
            }
            if (typeof shell.measure === 'function') shell.measure();
            feed.scrollTop = feed.scrollHeight;
            const rect = (el) => {
              const r = el.getBoundingClientRect();
              return { top: r.top, height: r.height, bottom: r.bottom };
            };
            window.__snap = () => {
              const root = document.documentElement;
              const envCs = getComputedStyle(document.getElementById('env-probe'));
              const vv = window.visualViewport;
              return {
                loadToken: \(loadToken),
                ready: Boolean(input),
                hasImpHost: Boolean(window.ImpHost && window.ImpHost.insets),
                errors: window.__errs.slice(),
                innerHeight: window.innerHeight,
                dvh: document.getElementById('dvh-probe').getBoundingClientRect().height,
                vvHeight: vv ? vv.height : window.innerHeight,
                vvOffsetTop: vv ? vv.offsetTop : 0,
                scrollY: window.scrollY,
                envTop: parseFloat(envCs.paddingTop) || 0,
                envBottom: parseFloat(envCs.paddingBottom) || 0,
                rootInsetTop: root.style.getPropertyValue('--imp-inset-top'),
                rootInsetBottom: root.style.getPropertyValue('--imp-inset-bottom'),
                rootInsetKb: root.style.getPropertyValue('--imp-inset-kb'),
                hostKbAttr: root.getAttribute('data-imp-host-kb'),
                shellInsetKb: shell.style.getPropertyValue('--imp-inset-kb'),
                kbOpen: shell.hasAttribute('data-kb-open'),
                inputFontSize: input ? (parseFloat(getComputedStyle(input).fontSize) || 0) : 0,
                topbar: rect(document.getElementById('pane-topbar')),
                topbarInner: rect(document.getElementById('topbar-inner')),
                main: rect(document.getElementById('pane-main')),
                bottombar: rect(document.getElementById('pane-bottombar')),
                input: input ? rect(input) : { top: 0, height: 0, bottom: 0 },
              };
            };
          </script>
        </body>
        </html>
        """
    }
}

@MainActor
final class WebViewKeyboardGeometryTests: XCTestCase {
    // Reuse and retain the hosted window and WKWebView across tests to avoid back-to-back
    // WebContentExtension churn and iOS 26/27 idle UIWindow deinit state-machine errors.
    private static var sharedHarness: WorkbenchHarness?
    private static var retainedWindows: [UIWindow] = []

    private func loadedHarness(
        scene: UIWindowScene? = nil,
        legacyServerListener: Bool
    ) async throws -> WorkbenchHarness {
        let targetScene: UIWindowScene
        if let scene {
            targetScene = scene
        } else {
            targetScene = try await activeWindowScene()
        }
        let harness: WorkbenchHarness
        if let existing = Self.sharedHarness, existing.window.windowScene === targetScene {
            harness = existing
        } else {
            if let existing = Self.sharedHarness {
                existing.hide()
                Self.retainedWindows.append(existing.window)
            }
            harness = try WorkbenchHarness(scene: targetScene, bundleRoot: try bundledUIRoot())
            Self.sharedHarness = harness
        }
        do {
            try await harness.load(legacyServerListener: legacyServerListener)
            return harness
        } catch {
            harness.hide()
            throw error
        }
    }

    private func activeWindowScene() async throws -> UIWindowScene {
        let deadline = Date().addingTimeInterval(10)
        while Date() < deadline {
            if let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }).first {
                return scene
            }
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        return try XCTUnwrap(nil, "No connected UIWindowScene in Impromptu test host")
    }

    private func bundledUIRoot() throws -> URL {
        let root = try XCTUnwrap(Bundle.main.resourceURL?.appendingPathComponent("ui-bundle", isDirectory: true))
        XCTAssertTrue(
            FileManager.default.fileExists(atPath: root.appendingPathComponent("ui/components/shell.css").path),
            "Expected bundled ui/components/shell.css at \(root.path)"
        )
        return root
    }

    private func assertGeometry(
        _ snap: GeometrySnapshot,
        baselineTopbarHeight: Double,
        safeTop: Double,
        expectedVisibleHeight: Double,
        expectedBottomInset: Double,
        webView: WKWebView,
        label: String
    ) {
        XCTAssertEqual(snap.errors, [], "\(label): unexpected JS/resource errors")
        XCTAssertTrue(snap.hasImpHost, "\(label): ImpHost bootstrap must attach")
        XCTAssertEqual(snap.innerHeight, expectedVisibleHeight, accuracy: 1, "\(label): innerHeight")
        XCTAssertEqual(snap.dvh, expectedVisibleHeight, accuracy: 1, "\(label): 100dvh")
        XCTAssertEqual(snap.vvHeight, expectedVisibleHeight, accuracy: 1, "\(label): visualViewport.height")
        XCTAssertEqual(snap.vvOffsetTop, 0, accuracy: 1, "\(label): visualViewport.offsetTop")
        XCTAssertEqual(snap.scrollY, 0, accuracy: 0.5, "\(label): window.scrollY")
        XCTAssertEqual(webView.scrollView.contentOffset, .zero, "\(label): WKScrollView.contentOffset")
        XCTAssertEqual(snap.shellInsetKb, "0px", "\(label): shell --imp-inset-kb")
        XCTAssertEqual(snap.hostKbAttr, "0", "\(label): data-imp-host-kb")
        XCTAssertEqual(snap.rootInsetBottom, "\(Int(expectedBottomInset.rounded()))px", "\(label): --imp-inset-bottom")
        XCTAssertEqual(snap.envBottom, expectedBottomInset, accuracy: 1, "\(label): env(safe-area-inset-bottom)")
        XCTAssertEqual(snap.topbar.top, 0, accuracy: 1, "\(label): #pane-topbar.top")
        XCTAssertGreaterThanOrEqual(snap.topbarInner.top, safeTop - 1, "\(label): topbar content below safeAreaInsets.top")
        XCTAssertEqual(snap.topbar.height, baselineTopbarHeight, accuracy: 1, "\(label): #pane-topbar must not crush")
        XCTAssertGreaterThanOrEqual(snap.topbar.bottom, snap.topbarInner.bottom - 1, "\(label): topbar encloses inner bar")
        XCTAssertEqual(snap.main.top, snap.topbar.bottom, accuracy: 1, "\(label): #pane-main starts flush below topbar")
        XCTAssertEqual(snap.main.bottom, snap.bottombar.top, accuracy: 1, "\(label): #pane-main ends flush above bottombar")
        XCTAssertGreaterThan(snap.main.height, 40, "\(label): #pane-main stays visible")
        XCTAssertEqual(snap.bottombar.bottom, expectedVisibleHeight, accuracy: 1, "\(label): #pane-bottombar flush above keyboard")
        XCTAssertGreaterThanOrEqual(snap.input.top, snap.bottombar.top - 1, "\(label): omnibox input not clipped at top")
        XCTAssertLessThanOrEqual(snap.input.bottom, expectedVisibleHeight + 1, "\(label): omnibox input above keyboard")
        XCTAssertGreaterThanOrEqual(snap.inputFontSize, 16, "\(label): omnibox font-size >= 16px avoids iOS auto-zoom")
    }

    func testCanonicalWorkbenchKeyboardGeometryCycles() async throws {
        let harness = try await loadedHarness(legacyServerListener: false)
        defer { harness.hide() }

        let hostH = harness.hostHeight
        let safeTop = Double(harness.safeArea.top)
        let safeBottom = Double(harness.safeArea.bottom)
        let baseline = try await harness.waitForSnapshot(description: "canonical baseline") {
            abs($0.innerHeight - hostH) <= 1 && $0.topbar.height >= safeTop + 40
        }
        try await harness.emitNativelyResizedInsets(keyboard: 0)
        try await harness.waitFrames()
        let settledBase = try await harness.waitForSnapshot(description: "settled baseline") {
            abs($0.innerHeight - hostH) <= 1 && $0.hostKbAttr == "0" && abs($0.envBottom - safeBottom) <= 1
        }
        XCTAssertEqual(settledBase.rootInsetKb, "")
        assertGeometry(
            settledBase,
            baselineTopbarHeight: baseline.topbar.height,
            safeTop: safeTop,
            expectedVisibleHeight: hostH,
            expectedBottomInset: safeBottom,
            webView: harness.webView,
            label: "base"
        )

        for cycle in 1...2 {
            for overlap in [396.0, 440.0, 44.0, 0.0] {
                let expectedH = hostH - overlap
                let expectedBottom = max(0, safeBottom - overlap)
                try await harness.applyKeyboard(overlap)
                // Verify PinnedWebViewScrollDelegate snaps unzoomed outer drift back to (0, 0).
                harness.webView.scrollView.setContentOffset(CGPoint(x: 0, y: 240), animated: false)
                XCTAssertEqual(harness.webView.scrollView.contentOffset, .zero)
                let snap = try await harness.waitForSnapshot(description: "c\(cycle) overlap=\(overlap)") {
                    abs($0.innerHeight - expectedH) <= 1
                        && abs($0.bottombar.bottom - expectedH) <= 1
                        && abs($0.envBottom - expectedBottom) <= 1
                }
                XCTAssertEqual(snap.rootInsetKb, "")
                assertGeometry(
                    snap,
                    baselineTopbarHeight: settledBase.topbar.height,
                    safeTop: safeTop,
                    expectedVisibleHeight: expectedH,
                    expectedBottomInset: expectedBottom,
                    webView: harness.webView,
                    label: "c\(cycle) overlap=\(overlap)"
                )
                if overlap == 0 {
                    XCTAssertEqual(snap.bottombar.height, settledBase.bottombar.height, accuracy: 1)
                    XCTAssertEqual(snap.main.height, settledBase.main.height, accuracy: 1)
                }
            }
        }

        // Oversized and non-finite overlaps clamp safely without crashing or drifting.
        let clampedHuge = WebViewShell.applyKeyboardOverlap(
            9999,
            to: harness.webView,
            bottomConstraint: harness.bottomConstraint,
            layoutHost: harness.viewController.view
        )
        XCTAssertEqual(Double(clampedHuge), hostH - 1, accuracy: 0.5)
        let clampedNaN = WebViewShell.applyKeyboardOverlap(
            .nan,
            to: harness.webView,
            bottomConstraint: harness.bottomConstraint,
            layoutHost: harness.viewController.view
        )
        XCTAssertEqual(clampedNaN, 0)
    }

    func testLegacyServerShellListenerNeverDoubleShrinksOrCrushesChrome() async throws {
        let harness = try await loadedHarness(legacyServerListener: true)
        defer { harness.hide() }

        let hostH = harness.hostHeight
        let safeTop = Double(harness.safeArea.top)
        let safeBottom = Double(harness.safeArea.bottom)
        let base = try await harness.waitForSnapshot(description: "legacy baseline") {
            abs($0.innerHeight - hostH) <= 1 && $0.topbar.height >= safeTop + 40
        }
        try await harness.emitNativelyResizedInsets(keyboard: 0)
        try await harness.waitFrames()

        for cycle in 1...2 {
            try await harness.applyKeyboard(396, emitBeforeResize: true)
            let open = try await harness.waitForSnapshot(description: "legacy c\(cycle) open") {
                abs($0.innerHeight - (hostH - 396)) <= 1
                    && abs($0.bottombar.bottom - (hostH - 396)) <= 1
                    && abs($0.envBottom) <= 1
            }
            XCTAssertEqual(open.rootInsetKb, "0px", "legacy listener must receive keyboard=0")
            assertGeometry(
                open,
                baselineTopbarHeight: base.topbar.height,
                safeTop: safeTop,
                expectedVisibleHeight: hostH - 396,
                expectedBottomInset: 0,
                webView: harness.webView,
                label: "legacy c\(cycle) open"
            )

            try await harness.applyKeyboard(0, emitBeforeResize: true)
            let closed = try await harness.waitForSnapshot(description: "legacy c\(cycle) closed") {
                abs($0.innerHeight - hostH) <= 1
                    && abs($0.bottombar.bottom - hostH) <= 1
                    && abs($0.envBottom - safeBottom) <= 1
            }
            XCTAssertEqual(closed.rootInsetKb, "0px")
            assertGeometry(
                closed,
                baselineTopbarHeight: base.topbar.height,
                safeTop: safeTop,
                expectedVisibleHeight: hostH,
                expectedBottomInset: safeBottom,
                webView: harness.webView,
                label: "legacy c\(cycle) closed"
            )
            XCTAssertEqual(closed.bottombar.height, base.bottombar.height, accuracy: 1)
            XCTAssertEqual(closed.main.height, base.main.height, accuracy: 1)
        }
    }

    func testTransientDoubleShrinkNeverPermanentlyCrushesShellChrome() async throws {
        let harness = try await loadedHarness(legacyServerListener: false)
        defer { harness.hide() }

        let hostH = harness.hostHeight
        let safeTop = Double(harness.safeArea.top)
        let safeBottom = Double(harness.safeArea.bottom)
        let base = try await harness.waitForSnapshot(description: "crush baseline") {
            abs($0.innerHeight - hostH) <= 1 && $0.topbar.height >= safeTop + 40
        }

        // Simulate an older iOS build transiently writing --imp-inset-kb: 396px while the
        // layout viewport is already shrunk by 396px (leaving ~82px of grid content height).
        try await harness.applyKeyboard(396)
        _ = try await harness.waitForSnapshot(description: "crush shrunk") {
            abs($0.innerHeight - (hostH - 396)) <= 1
        }
        _ = try await harness.webView.evaluateJavaScript("""
        document.documentElement.style.setProperty('--imp-inset-kb', '396px');
        document.getElementById('shell').measure();
        """)
        try await harness.waitFrames(3)
        let crushed = try await harness.waitForSnapshot(description: "crush applied") {
            $0.shellInsetKb == "396px"
        }
        XCTAssertEqual(
            crushed.topbar.height,
            base.topbar.height,
            accuracy: 1,
            "max-content grid track must keep #pane-topbar from crushing under transient double-shrink"
        )

        _ = try await harness.webView.evaluateJavaScript("""
        document.documentElement.style.setProperty('--imp-inset-kb', '0px');
        document.getElementById('shell').measure();
        """)
        try await harness.applyKeyboard(0)
        try await harness.waitFrames(3)
        let recovered = try await harness.waitForSnapshot(description: "crush recovered") {
            abs($0.innerHeight - hostH) <= 1 && $0.shellInsetKb == "0px" && abs($0.envBottom - safeBottom) <= 1
        }
        assertGeometry(
            recovered,
            baselineTopbarHeight: base.topbar.height,
            safeTop: safeTop,
            expectedVisibleHeight: hostH,
            expectedBottomInset: safeBottom,
            webView: harness.webView,
            label: "crush recovered"
        )
        XCTAssertEqual(recovered.bottombar.height, base.bottombar.height, accuracy: 1)
        XCTAssertEqual(recovered.main.height, base.main.height, accuracy: 1)
    }

    func testBottomConstraintFallbackAndRootViewControllerKeyboardNotifications() async throws {
        let scene = try await activeWindowScene()
        let harness = try await loadedHarness(scene: scene, legacyServerListener: false)
        let hostH = harness.hostHeight
        let safeTop = Double(harness.safeArea.top)
        let safeBottom = Double(harness.safeArea.bottom)
        do {
            let base = try await harness.waitForSnapshot(description: "fallback baseline") {
                abs($0.innerHeight - hostH) <= 1 && $0.topbar.height >= safeTop + 40
            }
            try await harness.applyKeyboard(396, allowObscuredContentInsets: false)
            XCTAssertEqual(harness.bottomConstraint.constant, -396, accuracy: 0.5)
            let open = try await harness.waitForSnapshot(description: "fallback open") {
                abs($0.innerHeight - (hostH - 396)) <= 1
                    && abs($0.bottombar.bottom - (hostH - 396)) <= 1
                    && abs($0.envBottom) <= 1
            }
            assertGeometry(
                open,
                baselineTopbarHeight: base.topbar.height,
                safeTop: safeTop,
                expectedVisibleHeight: hostH - 396,
                expectedBottomInset: 0,
                webView: harness.webView,
                label: "fallback open"
            )
            try await harness.applyKeyboard(0, allowObscuredContentInsets: false)
            XCTAssertEqual(harness.bottomConstraint.constant, 0, accuracy: 0.5)
            let closed = try await harness.waitForSnapshot(description: "fallback closed") {
                abs($0.innerHeight - hostH) <= 1
                    && abs($0.bottombar.bottom - hostH) <= 1
                    && abs($0.envBottom - safeBottom) <= 1
            }
            assertGeometry(
                closed,
                baselineTopbarHeight: base.topbar.height,
                safeTop: safeTop,
                expectedVisibleHeight: hostH,
                expectedBottomInset: safeBottom,
                webView: harness.webView,
                label: "fallback closed"
            )
            harness.hide()
        } catch {
            harness.hide()
            throw error
        }

        // Verify the live RootViewController reacts to real UIKit keyboard notifications
        // by shrinking Zone A's WKWebView natively and restoring it cleanly on dismiss.
        let appWindow = try XCTUnwrap(scene.windows.first(where: { $0.rootViewController is RootViewController }))
        let root = try XCTUnwrap(appWindow.rootViewController as? RootViewController)
        let zoneAWebView = try XCTUnwrap(root.view.subviews.compactMap { $0 as? WKWebView }.first)
        let screenBounds = scene.screen.bounds
        let kbHeight: CGFloat = 396
        let openFrame = CGRect(
            x: 0,
            y: screenBounds.maxY - kbHeight,
            width: screenBounds.width,
            height: kbHeight
        )
        let closedFrame = CGRect(x: 0, y: screenBounds.maxY, width: screenBounds.width, height: kbHeight)
        let nc = NotificationCenter.default
        nc.post(
            name: UIResponder.keyboardWillChangeFrameNotification,
            object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: openFrame)]
        )
        nc.post(
            name: UIResponder.keyboardWillShowNotification,
            object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: openFrame)]
        )
        nc.post(
            name: UIResponder.keyboardDidChangeFrameNotification,
            object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: openFrame)]
        )
        if #available(iOS 26.0, *),
           zoneAWebView.responds(to: #selector(setter: WKWebView.obscuredContentInsets)) {
            XCTAssertEqual(zoneAWebView.obscuredContentInsets.bottom, kbHeight, accuracy: 0.5)
            XCTAssertEqual(zoneAWebView.frame.height, root.view.bounds.height, accuracy: 0.5)
        } else {
            XCTAssertEqual(zoneAWebView.frame.height, root.view.bounds.height - kbHeight, accuracy: 0.5)
        }
        XCTAssertEqual(zoneAWebView.scrollView.contentOffset, .zero)

        nc.post(
            name: UIResponder.keyboardWillHideNotification,
            object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: closedFrame)]
        )
        nc.post(
            name: UIResponder.keyboardDidHideNotification,
            object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: closedFrame)]
        )
        if #available(iOS 26.0, *),
           zoneAWebView.responds(to: #selector(setter: WKWebView.obscuredContentInsets)) {
            XCTAssertEqual(zoneAWebView.obscuredContentInsets.bottom, 0, accuracy: 0.5)
        }
        XCTAssertEqual(zoneAWebView.frame.height, root.view.bounds.height, accuracy: 0.5)
        XCTAssertEqual(zoneAWebView.scrollView.contentOffset, .zero)
    }
}
