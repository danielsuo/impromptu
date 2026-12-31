import Foundation
import ImpromptuIOSCore
import UIKit
import WebKit

/// Native loopback demo session returned by `imp_mobile_demo_{start,reset}` (`impromptu_mobile.h`).
/// `authToken` stays strictly inside Swift and the isolated non-persistent `WKHTTPCookieStore`.
struct EmbeddedDemoSession: Sendable {
    let handleId: UInt64
    let baseURL: URL
    let port: Int
    let authToken: String
    let cookieName: String
    let uiVersion: String
    let storePath: String
    let storeAction: String

    /// Default landing URL opening the seeded `#sudoku` channel directly in the real Workbench UI.
    var initialURL: URL {
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else {
            return baseURL
        }
        if components.path.isEmpty { components.path = "/" }
        components.queryItems = [URLQueryItem(name: "channel", value: "sudoku")]
        return components.url ?? baseURL
    }
}

enum EmbeddedDemoError: LocalizedError, Sendable {
    case missingBundledStore
    case missingApplicationSupport
    case ffiFailure(String)
    case invalidResponse(String)

    var errorDescription: String? {
        switch self {
        case .missingBundledStore:
            return "Bundled demo.sqlite is missing from this app build."
        case .missingApplicationSupport:
            return "Application Support directory is unavailable."
        case let .ffiFailure(msg):
            return msg
        case let .invalidResponse(msg):
            return "Invalid embedded demo server response: \(msg)"
        }
    }
}

/// Low-level Swift wrapper over `impromptu_mobile.h` C-FFI entrypoints.
private enum EmbeddedDemoFFI {
    static func start(
        bundledDBPath: String,
        appSupportPath: String,
        appVersion: String,
        uiAssetsRootPath: String?
    ) async throws -> EmbeddedDemoSession {
        var payload: [String: Any] = [
            "bundled_db_path": bundledDBPath,
            "app_support_dir": appSupportPath,
            "app_version": appVersion,
        ]
        if let uiAssetsRootPath, !uiAssetsRootPath.isEmpty {
            payload["ui_assets_root"] = uiAssetsRootPath
        }
        let jsonData = try JSONSerialization.data(withJSONObject: payload)
        let configJSON = String(decoding: jsonData, as: UTF8.self)
        return try await Task.detached(priority: .userInitiated) {
            let raw = configJSON.withCString { cStr -> String? in
                guard let ptr = imp_mobile_demo_start(cStr) else { return nil }
                defer { imp_mobile_string_free(ptr) }
                return String(cString: ptr)
            }
            return try parseSession(raw)
        }.value
    }

    static func reset(handleId: UInt64) async throws -> EmbeddedDemoSession {
        try await Task.detached(priority: .userInitiated) {
            let raw: String? = {
                guard let ptr = imp_mobile_demo_reset(handleId) else { return nil }
                defer { imp_mobile_string_free(ptr) }
                return String(cString: ptr)
            }()
            return try parseSession(raw)
        }.value
    }

    static func stop(handleId: UInt64) async {
        await Task.detached(priority: .utility) {
            if let ptr = imp_mobile_demo_stop(handleId) {
                imp_mobile_string_free(ptr)
            }
        }.value
    }

    private static func parseSession(_ raw: String?) throws -> EmbeddedDemoSession {
        guard let raw, let data = raw.data(using: .utf8),
              let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
            throw EmbeddedDemoError.invalidResponse("malformed JSON")
        }
        guard (obj["ok"] as? Bool) == true else {
            let message = (obj["error"] as? String) ?? "Failed to start embedded Impromptu demo server."
            throw EmbeddedDemoError.ffiFailure(message)
        }
        guard let handleNum = obj["handle_id"] as? NSNumber,
              let baseRaw = obj["base_url"] as? String,
              let baseURL = URL(string: baseRaw),
              baseURL.scheme == "http",
              baseURL.host == "127.0.0.1",
              let port = obj["port"] as? Int,
              port > 0,
              let authToken = obj["auth_token"] as? String,
              !authToken.isEmpty,
              let cookieName = obj["cookie_name"] as? String,
              !cookieName.isEmpty,
              let uiVersion = obj["ui_version"] as? String,
              !uiVersion.isEmpty else {
            throw EmbeddedDemoError.invalidResponse("missing required session fields")
        }
        let storePath = (obj["store_path"] as? String) ?? ""
        let storeAction = (obj["store_action"] as? String) ?? "reused_existing"
        return EmbeddedDemoSession(
            handleId: handleNum.uint64Value,
            baseURL: baseURL,
            port: port,
            authToken: authToken,
            cookieName: cookieName,
            uiVersion: uiVersion,
            storePath: storePath,
            storeAction: storeAction
        )
    }
}

@MainActor
protocol EmbeddedDemoControllerDelegate: AnyObject {
    func embeddedDemoDidRequestExternalURL(_ url: URL)
    func embeddedDemoOpenExternal(_ url: URL) async -> Bool
    func embeddedDemoShareOut(title: String?, text: String?, url: URL?) async -> Bool
    func embeddedDemoTriggerHaptic(_ kind: HapticKind)
    func embeddedDemoDidUpdateStatusBar(_ appearance: StatusBarAppearance)
    func embeddedDemoDidRequestSwitcher()
    func embeddedDemoDidUpdateUIBundle(_ status: UIBundleStatus)
}

/// Hosts the full Impromptu Web UI backed by the embedded in-process Rust
/// `impromptu_store` + `impromptu_ui` server and writable copy of `demo.sqlite`
/// inside an isolated non-persistent `WKWebView` (`specs/mobile-native.md` §2.5–§2.6).
@MainActor
final class EmbeddedDemoController: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandlerWithReply, UIScrollViewDelegate {
    weak var delegate: EmbeddedDemoControllerDelegate?

    /// Default stage cadence (seconds) when Demo Mode auto-starts its 4-stage Dynamic Island preview.
    static let defaultLiveActivityCycleSeconds: TimeInterval = 6.0

    private let appVersion: String
    private let uiBundleManager: UIBundleManager
    private let liveActivityManager: LiveActivityManager
    private let nativeIntakeController: NativeIntakeController?
    private weak var hostContainer: UIView?
    private var session: EmbeddedDemoSession?
    private var webView: WKWebView?
    private var impHostGate: ImpHostGate?
    private var demoServerURL: NormalizedServerURL?
    private var eventChannel = ""
    private var eventToken = ""
    private var pendingDeepLink: InstanceRoute?
    private var snapshotOverlay: UIView?
    private var bootWatchdogTask: Task<Void, Never>?
    private var demoLiveActivityStartTask: Task<Void, Never>?
    private var currentNavigation: WKNavigation?
    private var currentLoadCommitted = false
    private var isNativeIntakeReady = false
    private var didAttemptRollbackForLoad = false
    private var latestInsets: SafeInsets = .zero
    private var latestConstraints: HostConstraints = .none
    private var loadGeneration: UInt64 = 0
    private var sessionEpoch: UInt64 = 0
    private var lifecycleBusy = false
    private var isResettingScrollOffset = false

    private(set) var isActive = false
    private(set) var loadedUIVersion: String?
    private(set) var statusBarAppearance: StatusBarAppearance?
    #if DEBUG
    /// Active Debug-only live-host URL (`--live-url` / `IMP_DEV_LIVE_URL`) when running without
    /// the embedded loopback SQLite demo server.
    private(set) var debugLiveServerURL: NormalizedServerURL?
    #endif

    init(
        appVersion: String,
        uiBundleManager: UIBundleManager,
        hostContainer: UIView,
        liveActivityManager: LiveActivityManager? = nil,
        nativeIntakeController: NativeIntakeController? = nil
    ) {
        self.appVersion = appVersion
        self.uiBundleManager = uiBundleManager
        self.hostContainer = hostContainer
        self.liveActivityManager = liveActivityManager ?? .shared
        self.nativeIntakeController = nativeIntakeController
        super.init()
    }

    func nativeIntakeTarget() -> NativeIntakeTarget? {
        guard isActive,
              isNativeIntakeReady,
              currentLoadCommitted,
              let webView,
              let currentURL = webView.url,
              isSameDemoOrigin(currentURL),
              let serverURL = demoServerURL,
              serverURL.allowsImpHost(for: currentURL) else {
            return nil
        }
        return NativeIntakeTarget(
            token: NativeIntakeSurfaceToken(surface: .demo, generation: loadGeneration),
            webView: webView,
            isURLAllowed: { [weak self] url in
                guard let self, let url else { return false }
                return self.isSameDemoOrigin(url) && serverURL.allowsImpHost(for: url)
            }
        )
    }

    var activeUIVersion: String? {
        session?.uiVersion
    }

    /// Opens Demo Mode in `hostContainer`, copying the read-only bundled `demo.sqlite`
    /// into `<Application Support>/demo/store.db` on first launch or app version bump.
    func open(
        initialDeepLink: LiveActivityDeepLink? = nil,
        autoStartLiveActivity: Bool = true
    ) async -> JSONValue {
        guard !lifecycleBusy else {
            return .object([
                "state": .string("unavailable"),
                "reason": .string("Demo workspace operation already in progress."),
            ])
        }
        lifecycleBusy = true
        sessionEpoch &+= 1
        let epoch = sessionEpoch
        #if DEBUG
        debugLiveServerURL = nil
        #endif
        defer { lifecycleBusy = false }
        do {
            let activeSession: EmbeddedDemoSession
            if let existing = session {
                activeSession = existing
            } else {
                let started = try await startNewSession()
                guard sessionEpoch == epoch else {
                    await EmbeddedDemoFFI.stop(handleId: started.handleId)
                    return .object([
                        "state": .string("unavailable"),
                        "reason": .string("Demo launch cancelled."),
                    ])
                }
                session = started
                activeSession = started
            }
            let wv = ensureWebView()
            await installAuthCookie(for: activeSession, in: wv)
            guard sessionEpoch == epoch else {
                return .object([
                    "state": .string("unavailable"),
                    "reason": .string("Demo launch cancelled."),
                ])
            }
            let activeVersion = await uiBundleManager.status().activeVersion
            try? await uiBundleManager.beginBootAttempt(uiVersion: activeVersion)
            guard sessionEpoch == epoch else {
                return .object([
                    "state": .string("unavailable"),
                    "reason": .string("Demo launch cancelled."),
                ])
            }
            didAttemptRollbackForLoad = false
            pendingDeepLink = nil
            isActive = true
            configureImpHostBridge(for: activeSession, in: wv, rotateEventChannel: true)
            wv.isHidden = false
            hostContainer?.bringSubviewToFront(wv)
            let landingURL = resolveLandingURL(for: activeSession, deepLink: initialDeepLink)
            loadURL(landingURL, in: wv, expectedVersion: activeVersion)
            if autoStartLiveActivity {
                startDemoLiveActivityIfNeeded(forEpoch: epoch, restartIfActive: false)
            }
            return .object([
                "state": .string("opened"),
                "uiVersion": .string(activeSession.uiVersion),
                "storeAction": .string(activeSession.storeAction),
            ])
        } catch {
            return .object([
                "state": .string("unavailable"),
                "reason": .string(error.localizedDescription),
            ])
        }
    }

    /// Atomically replaces `<Application Support>/demo/store.db` with a fresh copy
    /// of the immutable bundled `demo.sqlite` and reloads the real Impromptu Web UI.
    func reset(autoStartLiveActivity: Bool = true) async -> JSONValue {
        guard !lifecycleBusy else {
            return .object([
                "state": .string("unavailable"),
                "reason": .string("Demo workspace operation already in progress."),
            ])
        }
        lifecycleBusy = true
        sessionEpoch &+= 1
        let epoch = sessionEpoch
        #if DEBUG
        debugLiveServerURL = nil
        #endif
        defer { lifecycleBusy = false }
        do {
            let updated: EmbeddedDemoSession
            if let existing = session {
                // `imp_mobile_demo_reset` consumes `handleId` before re-copying the store;
                // clear `session` first so a thrown error never leaves a stale handle.
                session = nil
                updated = try await EmbeddedDemoFFI.reset(handleId: existing.handleId)
            } else {
                let started = try await startNewSession()
                guard sessionEpoch == epoch else {
                    await EmbeddedDemoFFI.stop(handleId: started.handleId)
                    return .object([
                        "state": .string("unavailable"),
                        "reason": .string("Demo reset cancelled."),
                    ])
                }
                updated = try await EmbeddedDemoFFI.reset(handleId: started.handleId)
            }
            guard sessionEpoch == epoch else {
                await EmbeddedDemoFFI.stop(handleId: updated.handleId)
                return .object([
                    "state": .string("unavailable"),
                    "reason": .string("Demo reset cancelled."),
                ])
            }
            session = updated
            return await reloadAfterReset(
                updated,
                epoch: epoch,
                autoStartLiveActivity: autoStartLiveActivity
            )
        } catch {
            return .object([
                "state": .string("unavailable"),
                "reason": .string(error.localizedDescription),
            ])
        }
    }

    /// State-preserving zero-flash hot-reload after `UIBundleManager` atomically swaps `ui-bundles/current`.
    func hotReloadActiveBundle(expectedVersion: String) async {
        guard isActive, let activeSession = session, let wv = webView else { return }
        let epoch = sessionEpoch
        let preservedPath = await captureNavigationSuffix(in: wv)
        guard sessionEpoch == epoch,
              isActive,
              session?.handleId == activeSession.handleId,
              webView === wv else {
            return
        }
        try? await uiBundleManager.beginBootAttempt(uiVersion: expectedVersion)
        guard sessionEpoch == epoch,
              isActive,
              session?.handleId == activeSession.handleId,
              webView === wv else {
            return
        }
        installSnapshotOverlay(over: wv)
        didAttemptRollbackForLoad = false
        configureImpHostBridge(for: activeSession, in: wv, rotateEventChannel: true)
        let targetURL = URL(string: preservedPath, relativeTo: activeSession.baseURL)?.absoluteURL
            ?? activeSession.baseURL
        loadURL(targetURL, in: wv, expectedVersion: expectedVersion)
    }

    #if DEBUG
    /// Opens a validated live Impromptu host directly in the isolated `.nonPersistent()` Zone B
    /// `WKWebView` (Debug builds only), exposing safe-area insets, haptics, status-bar sync, host
    /// constraints, local Live Activities, share out, switcher, and `ImpNativeIntake` without
    /// starting the embedded `demo.sqlite` server or touching `UIBundleManager` OTA state.
    @discardableResult
    func openDebugLiveHost(_ serverURL: NormalizedServerURL) async -> Bool {
        guard !lifecycleBusy, let entryURL = DebugLiveHostConfig.entryURL(for: serverURL) else {
            return false
        }
        lifecycleBusy = true
        sessionEpoch &+= 1
        let epoch = sessionEpoch
        defer { lifecycleBusy = false }

        bootWatchdogTask?.cancel()
        bootWatchdogTask = nil
        demoLiveActivityStartTask?.cancel()
        demoLiveActivityStartTask = nil
        if let prior = session {
            session = nil
            await EmbeddedDemoFFI.stop(handleId: prior.handleId)
            guard sessionEpoch == epoch else { return false }
        }

        debugLiveServerURL = serverURL
        didAttemptRollbackForLoad = false
        pendingDeepLink = nil
        loadedUIVersion = nil
        isActive = true
        let wv = ensureWebView()
        configureImpHostBridge(for: serverURL, in: wv, rotateEventChannel: true)
        wv.isHidden = false
        hostContainer?.bringSubviewToFront(wv)
        loadGeneration &+= 1
        currentLoadCommitted = false
        isNativeIntakeReady = false
        currentNavigation = wv.load(URLRequest(url: entryURL, cachePolicy: .reloadIgnoringLocalCacheData))
        return true
    }

    /// Reloads the active Debug live host from origin, bypassing local HTTP caches.
    func reloadDebugLiveHost() {
        guard isActive, let serverURL = debugLiveServerURL, let wv = webView else { return }
        loadGeneration &+= 1
        currentLoadCommitted = false
        isNativeIntakeReady = false
        if let currentURL = wv.url, serverURL.contains(currentURL) {
            currentNavigation = wv.reloadFromOrigin()
        } else if let entryURL = DebugLiveHostConfig.entryURL(for: serverURL) {
            currentNavigation = wv.load(URLRequest(url: entryURL, cachePolicy: .reloadIgnoringLocalCacheData))
        }
    }
    #endif

    /// Hides the demo `WKWebView` and stops the embedded loopback server cleanly.
    func close() async {
        sessionEpoch &+= 1
        bootWatchdogTask?.cancel()
        bootWatchdogTask = nil
        demoLiveActivityStartTask?.cancel()
        demoLiveActivityStartTask = nil
        currentNavigation = nil
        currentLoadCommitted = false
        isNativeIntakeReady = false
        loadGeneration &+= 1
        isActive = false
        #if DEBUG
        debugLiveServerURL = nil
        #endif
        nativeIntakeController?.revokeSurface(.demo)
        loadedUIVersion = nil
        statusBarAppearance = nil
        impHostGate = nil
        demoServerURL = nil
        eventChannel = ""
        eventToken = ""
        pendingDeepLink = nil
        clearSnapshotOverlay(animated: false)
        // Tear down WebView and detach `session` synchronously BEFORE the first `await` so a
        // rapid exit-and-reopen while ActivityKit suspends can never reuse or lose a new session.
        if let wv = webView {
            wv.stopLoading()
            wv.navigationDelegate = nil
            wv.uiDelegate = nil
            wv.scrollView.delegate = nil
            let ucc = wv.configuration.userContentController
            ucc.removeScriptMessageHandler(forName: ImpromptuConstants.impHostHandlerName, contentWorld: .page)
            ucc.removeScriptMessageHandler(forName: ImpromptuConstants.nativeIntakeHandlerName, contentWorld: .page)
            ucc.removeAllUserScripts()
            wv.removeFromSuperview()
            webView = nil
        }
        let active = session
        session = nil
        await liveActivityManager.handleDemoExit()
        if let active {
            await EmbeddedDemoFFI.stop(handleId: active.handleId)
        }
    }

    func updateInsets(_ insets: SafeInsets) {
        resetKeyboardScrollOffsetIfUnzoomed()
        if insets != latestInsets {
            latestInsets = insets
            if let session, let wv = webView {
                configureImpHostBridge(for: session, in: wv, rotateEventChannel: false)
            }
            #if DEBUG
            if session == nil, let live = debugLiveServerURL, let wv = webView {
                configureImpHostBridge(for: live, in: wv, rotateEventChannel: false)
            }
            #endif
        }
        applyInsetsIfLoaded()
    }

    func resetKeyboardScrollOffsetIfUnzoomed() {
        webView?.resetKeyboardScrollOffsetIfUnzoomed()
    }

    /// Demo and Debug live-host views host the pinned `100dvh` Workbench shell. Pin unzoomed
    /// outer `WKScrollView` offsets to `(0, 0)` so WebKit's input-focus pan cannot push the
    /// header off-screen while preserving inner scrolling, interactive dismiss, and pinch-zoom.
    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard let wv = webView, scrollView === wv.scrollView, !isResettingScrollOffset else {
            return
        }
        isResettingScrollOffset = true
        defer { isResettingScrollOffset = false }
        wv.resetKeyboardScrollOffsetIfUnzoomed()
    }

    func updateConstraints(_ constraints: HostConstraints) {
        if constraints != latestConstraints {
            latestConstraints = constraints
            if let session, let wv = webView {
                configureImpHostBridge(for: session, in: wv, rotateEventChannel: false)
            }
            #if DEBUG
            if session == nil, let live = debugLiveServerURL, let wv = webView {
                configureImpHostBridge(for: live, in: wv, rotateEventChannel: false)
            }
            #endif
        }
        applyConstraintsIfLoaded()
    }

    /// Delivers a validated `InstanceRoute` deep link into the running Demo Workbench without
    /// loading any external URL; queues until `didFinish` if initial navigation is still committing.
    func deliverDeepLink(_ route: InstanceRoute) {
        guard isActive else { return }
        if currentLoadCommitted, dispatchDemoEvent(kind: "deepLink", payload: route.toJSONValue()) {
            pendingDeepLink = nil
        } else {
            pendingDeepLink = route
        }
    }

    // MARK: - WKScriptMessageHandlerWithReply (imp-host-v1)

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        if message.name == ImpromptuConstants.nativeIntakeHandlerName {
            guard isActive,
                  let intake = nativeIntakeController,
                  let serverURL = demoServerURL else {
                replyHandler(nil, BridgeError.encodeReplyError(code: "unauthorized_frame", message: "Bridge unavailable."))
                return
            }
            let frame = message.frameInfo.makeFrameContext(webViewURL: webView?.url)
            intake.handleMessage(
                body: message.body,
                frame: frame,
                token: NativeIntakeSurfaceToken(surface: .demo, generation: loadGeneration),
                pairedServer: serverURL,
                onReady: { [weak self] in
                    guard let self, self.isActive, self.currentLoadCommitted else { return }
                    self.isNativeIntakeReady = true
                },
                replyHandler: replyHandler
            )
            return
        }
        guard message.name == ImpromptuConstants.impHostHandlerName,
              isActive,
              var gate = impHostGate else {
            replyHandler(nil, BridgeError.encodeReplyError(code: "unauthorized_frame", message: "Bridge unavailable."))
            return
        }
        let frame = message.frameInfo.makeFrameContext(webViewURL: webView?.url)
        let request: ImpHostRequest
        #if DEBUG
        let gateIsOnline = debugLiveServerURL != nil
        #else
        let gateIsOnline = false
        #endif
        do {
            request = try gate.authorize(
                frame: frame,
                body: message.body,
                now: ProcessInfo.processInfo.systemUptime,
                isOnline: gateIsOnline
            )
            impHostGate = gate
        } catch let err as BridgeError {
            impHostGate = gate
            replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            return
        } catch {
            impHostGate = gate
            replyHandler(nil, BridgeError.encodeReplyError(code: "invalid_envelope", message: "Invalid request."))
            return
        }

        Task { @MainActor [weak self] in
            guard let self, self.isActive else {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: "Demo closed."))
                return
            }
            do {
                let reply = try await self.dispatchDemoImpHost(request)
                try reply.validate(rejectTier1Keys: true)
                replyHandler(reply.toFoundation(), nil)
            } catch let err as BridgeError {
                replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            } catch {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: error.localizedDescription))
            }
        }
    }

    private func dispatchDemoImpHost(_ request: ImpHostRequest) async throws -> JSONValue {
        switch request {
        case .openInstanceSwitcher:
            delegate?.embeddedDemoDidRequestSwitcher()
            return .object(["ok": .bool(true)])
        case let .openExternal(url):
            let opened = await delegate?.embeddedDemoOpenExternal(url) ?? false
            return .object(["opened": .bool(opened)])
        case let .shareOut(title, text, url):
            let shared = await delegate?.embeddedDemoShareOut(title: title, text: text, url: url) ?? false
            return .object(["shared": .bool(shared)])
        case let .hapticsTrigger(kind):
            delegate?.embeddedDemoTriggerHaptic(kind)
            return .object(["ok": .bool(true)])
        case let .statusBarSetStyle(appearance):
            applyStatusBarAppearance(appearance)
            delegate?.embeddedDemoDidUpdateStatusBar(appearance)
            return .object(["ok": .bool(true)])
        case let .liveActivity(liveRequest):
            return await liveActivityManager.handleBridgeRequest(
                liveRequest,
                instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
                defaultWorkspaceLabel: ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
                isDemoContext: true
            )
        default:
            throw BridgeError.unknownOp("unsupported_in_demo")
        }
    }

    private func applyStatusBarAppearance(_ appearance: StatusBarAppearance) {
        statusBarAppearance = appearance
        let surface = appearance.rgb?.uiColor ?? (UIColor(named: "LaunchBackground") ?? .systemBackground)
        webView?.backgroundColor = surface
        webView?.scrollView.backgroundColor = surface
        webView?.underPageBackgroundColor = surface
    }

    // MARK: - WKNavigationDelegate & WKUIDelegate

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.cancel)
            return
        }
        if !navigationAction.targetFrame.map(\.isMainFrame).unwrap(or: true) {
            if isSameDemoOrigin(url) || url.absoluteString == "about:blank" || url.absoluteString == "about:srcdoc" {
                decisionHandler(.allow)
            } else {
                decisionHandler(.cancel)
            }
            return
        }
        if isSameDemoOrigin(url) {
            decisionHandler(.allow)
            return
        }
        decisionHandler(.cancel)
        if url.scheme?.lowercased() == "https" {
            delegate?.embeddedDemoDidRequestExternalURL(url)
        }
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        applyConstraintsIfLoaded()
        applyInsetsIfLoaded()
        #if DEBUG
        if debugLiveServerURL != nil {
            // Allow page-initiated reloads (e.g. SSE `frontend_reload`) to stay committed.
            if navigation != currentNavigation {
                loadGeneration &+= 1
                isNativeIntakeReady = false
            }
            currentNavigation = navigation
            currentLoadCommitted = true
            return
        }
        #endif
        guard let current = currentNavigation, navigation == current else { return }
        currentLoadCommitted = true
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        applyConstraintsIfLoaded()
        #if DEBUG
        let isTrackedNavigation = debugLiveServerURL != nil
            || (currentNavigation != nil && navigation == currentNavigation)
        guard isTrackedNavigation else { return }
        #else
        guard let current = currentNavigation, navigation == current else { return }
        #endif
        currentLoadCommitted = true
        applyInsetsIfLoaded()
        if let queued = pendingDeepLink {
            pendingDeepLink = nil
            _ = dispatchDemoEvent(kind: "deepLink", payload: queued.toJSONValue())
        }
        isNativeIntakeReady = true
        nativeIntakeController?.scheduleFlush()
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        guard shouldTreatNavigationErrorAsBootFailure(navigation: navigation, error: error) else { return }
        handleBootFailure(reason: "provisional navigation failed: \(error.localizedDescription)")
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        guard shouldTreatNavigationErrorAsBootFailure(navigation: navigation, error: error) else { return }
        handleBootFailure(reason: "navigation failed: \(error.localizedDescription)")
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        currentLoadCommitted = false
        isNativeIntakeReady = false
        handleBootFailure(reason: "WebContent process terminated during UI boot")
    }

    private func shouldTreatNavigationErrorAsBootFailure(navigation: WKNavigation?, error: Error) -> Bool {
        let nsError = error as NSError
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled {
            return false
        }
        guard let current = currentNavigation, let navigation, navigation == current else {
            return false
        }
        return true
    }

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url, url.scheme?.lowercased() == "https" {
            delegate?.embeddedDemoDidRequestExternalURL(url)
        }
        return nil
    }

    func webView(
        _ webView: WKWebView,
        requestMediaCapturePermissionFor origin: WKSecurityOrigin,
        initiatedByFrame frame: WKFrameInfo,
        type: WKMediaCaptureType,
        decisionHandler: @escaping (WKPermissionDecision) -> Void
    ) {
        let ctx = frame.makeFrameContext(webViewURL: webView.url)
        if type == .microphone,
           let serverURL = demoServerURL,
           (try? FrameGuard.verifyZoneB(ctx, pairedServer: serverURL)) != nil {
            decisionHandler(.prompt)
        } else {
            decisionHandler(.deny)
        }
    }

    // MARK: - Private helpers

    private func startNewSession() async throws -> EmbeddedDemoSession {
        guard let bundledDB = Bundle.main.resourceURL?
            .appendingPathComponent(ImpromptuConstants.bundledDemoStoreFile, isDirectory: false),
              FileManager.default.fileExists(atPath: bundledDB.path) else {
            throw EmbeddedDemoError.missingBundledStore
        }
        guard let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first else {
            throw EmbeddedDemoError.missingApplicationSupport
        }
        try FileManager.default.createDirectory(at: appSupport, withIntermediateDirectories: true)
        _ = try? await uiBundleManager.prepare()
        let assetsRoot = await uiBundleManager.activeAssetsRootPath()
        return try await EmbeddedDemoFFI.start(
            bundledDBPath: bundledDB.path,
            appSupportPath: appSupport.path,
            appVersion: appVersion,
            uiAssetsRootPath: assetsRoot
        )
    }

    private func reloadAfterReset(
        _ updated: EmbeddedDemoSession,
        epoch: UInt64,
        autoStartLiveActivity: Bool
    ) async -> JSONValue {
        if isActive {
            let wv = ensureWebView()
            await installAuthCookie(for: updated, in: wv)
            guard sessionEpoch == epoch, isActive else {
                return .object([
                    "state": .string("unavailable"),
                    "reason": .string("Demo reset cancelled."),
                ])
            }
            let activeVersion = await uiBundleManager.status().activeVersion
            try? await uiBundleManager.beginBootAttempt(uiVersion: activeVersion)
            guard sessionEpoch == epoch, isActive else {
                return .object([
                    "state": .string("unavailable"),
                    "reason": .string("Demo reset cancelled."),
                ])
            }
            didAttemptRollbackForLoad = false
            pendingDeepLink = nil
            configureImpHostBridge(for: updated, in: wv, rotateEventChannel: true)
            wv.isHidden = false
            hostContainer?.bringSubviewToFront(wv)
            loadURL(updated.initialURL, in: wv, expectedVersion: activeVersion)
            if autoStartLiveActivity {
                startDemoLiveActivityIfNeeded(forEpoch: epoch, restartIfActive: true)
            }
        }
        return .object([
            "state": .string("opened"),
            "uiVersion": .string(updated.uiVersion),
            "storeAction": .string(updated.storeAction),
        ])
    }

    private func ensureWebView() -> WKWebView {
        if let existing = webView { return existing }
        let config = WKWebViewConfiguration()
        // Dedicated ephemeral partition: never shares cookies, IndexedDB, or cache
        // with Zone A (`capacitor://localhost`) or any paired Zone B server.
        config.websiteDataStore = .nonPersistent()
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        let ucc = WKUserContentController()
        let weakHandler = WeakScriptMessageHandlerWithReply(delegate: self)
        ucc.addScriptMessageHandler(
            weakHandler,
            contentWorld: .page,
            name: ImpromptuConstants.impHostHandlerName
        )
        ucc.addScriptMessageHandler(
            weakHandler,
            contentWorld: .page,
            name: ImpromptuConstants.nativeIntakeHandlerName
        )
        config.userContentController = ucc

        let wv = WKWebView(frame: .zero, configuration: config)
        wv.translatesAutoresizingMaskIntoConstraints = false
        wv.navigationDelegate = self
        wv.uiDelegate = self
        wv.scrollView.delegate = self
        wv.scrollView.contentInsetAdjustmentBehavior = .never
        wv.scrollView.keyboardDismissMode = .interactive
        wv.scrollView.bounces = false
        wv.scrollView.alwaysBounceVertical = false
        wv.scrollView.alwaysBounceHorizontal = false
        wv.allowsBackForwardNavigationGestures = false
        wv.isOpaque = false
        let bg = statusBarAppearance?.rgb?.uiColor ?? (UIColor(named: "LaunchBackground") ?? .systemBackground)
        wv.backgroundColor = bg
        wv.scrollView.backgroundColor = bg
        wv.underPageBackgroundColor = bg
        #if DEBUG
        wv.isInspectable = true
        #endif
        let touchRecognizer = TouchActivationRecognizer { [weak self] in
            self?.impHostGate?.recordUserActivation(at: ProcessInfo.processInfo.systemUptime)
        }
        wv.addGestureRecognizer(touchRecognizer)
        if let container = hostContainer {
            container.addSubview(wv)
            NSLayoutConstraint.activate([
                wv.topAnchor.constraint(equalTo: container.topAnchor),
                wv.leadingAnchor.constraint(equalTo: container.leadingAnchor),
                wv.trailingAnchor.constraint(equalTo: container.trailingAnchor),
                wv.bottomAnchor.constraint(equalTo: container.bottomAnchor),
            ])
        }
        webView = wv
        return wv
    }

    private func installAuthCookie(for session: EmbeddedDemoSession, in webView: WKWebView) async {
        var props: [HTTPCookiePropertyKey: Any] = [
            .name: session.cookieName,
            .value: session.authToken,
            .domain: "127.0.0.1",
            .path: "/",
            .sameSitePolicy: HTTPCookieStringPolicy.sameSiteStrict,
        ]
        props[HTTPCookiePropertyKey("HttpOnly")] = "TRUE"
        guard let cookie = HTTPCookie(properties: props) else { return }
        await webView.configuration.websiteDataStore.httpCookieStore.setCookie(cookie)
    }

    private func loadURL(_ url: URL, in webView: WKWebView, expectedVersion: String) {
        loadGeneration &+= 1
        let gen = loadGeneration
        bootWatchdogTask?.cancel()
        currentLoadCommitted = false
        isNativeIntakeReady = false
        loadedUIVersion = expectedVersion
        let request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        currentNavigation = webView.load(request)

        let timeout = ImpromptuConstants.uiBundleBootTimeoutSeconds
        bootWatchdogTask = Task { @MainActor [weak self] in
            let deadline = Date().addingTimeInterval(timeout)
            while !Task.isCancelled && Date() < deadline {
                try? await Task.sleep(nanoseconds: 150_000_000)
                guard let self, self.loadGeneration == gen, let wv = self.webView else { return }
                // Never probe the previously loaded document before the new `WKNavigation`
                // has committed; otherwise a slow commit would confirm `expectedVersion`
                // against the pre-reload DOM and mask a broken hot-reload bundle.
                guard self.currentLoadCommitted else { continue }
                let ready = await self.probeBootReady(in: wv)
                guard !Task.isCancelled, self.loadGeneration == gen, self.currentLoadCommitted else { return }
                if ready {
                    self.clearSnapshotOverlay(animated: true)
                    if let confirmed = try? await self.uiBundleManager.confirmBootReady(uiVersion: expectedVersion) {
                        self.delegate?.embeddedDemoDidUpdateUIBundle(confirmed)
                    }
                    return
                }
            }
            guard let self, !Task.isCancelled, self.loadGeneration == gen else { return }
            self.handleBootFailure(reason: "UI bundle '\(expectedVersion)' exceeded \(Int(timeout))s boot handshake timeout")
        }
    }

    private func probeBootReady(in webView: WKWebView) async -> Bool {
        let probe = """
        const main = document.querySelector('imp-shell[data-widget="workbench.shell"] [data-slot="main"]');
        return Boolean(
          document.readyState !== 'loading' &&
          main &&
          main.childElementCount > 0
        );
        """
        do {
            let result = try await webView.callAsyncJavaScript(probe, arguments: [:], in: nil, contentWorld: .page)
            return (result as? Bool) == true
        } catch {
            return false
        }
    }

    private func handleBootFailure(reason: String) {
        bootWatchdogTask?.cancel()
        bootWatchdogTask = nil
        #if DEBUG
        if debugLiveServerURL != nil {
            // Never roll back or quarantine an OTA bundle when a Debug live host fails or restarts.
            clearSnapshotOverlay(animated: false)
            return
        }
        #endif
        guard isActive, !didAttemptRollbackForLoad else {
            clearSnapshotOverlay(animated: false)
            return
        }
        didAttemptRollbackForLoad = true
        let epoch = sessionEpoch
        Task { @MainActor [weak self] in
            guard let self, self.sessionEpoch == epoch, self.isActive else { return }
            let current = await self.uiBundleManager.status()
            guard self.sessionEpoch == epoch, self.isActive, current.activeSource == .hotReload else {
                self.clearSnapshotOverlay(animated: false)
                return
            }
            if let rolledBack = try? await self.uiBundleManager.rollback(reason: reason) {
                if self.sessionEpoch == epoch,
                   self.isActive,
                   let activeSession = self.session,
                   let wv = self.webView {
                    self.loadURL(activeSession.initialURL, in: wv, expectedVersion: rolledBack.activeVersion)
                } else {
                    self.clearSnapshotOverlay(animated: false)
                }
                self.delegate?.embeddedDemoDidUpdateUIBundle(rolledBack)
            } else {
                self.clearSnapshotOverlay(animated: false)
            }
        }
    }

    private func captureNavigationSuffix(in webView: WKWebView) async -> String {
        let script = "return (location.pathname || '/') + (location.search || '') + (location.hash || '');"
        if let suffix = (try? await webView.callAsyncJavaScript(script, arguments: [:], in: nil, contentWorld: .page)) as? String,
           suffix.hasPrefix("/"), !suffix.hasPrefix("//") {
            return suffix
        }
        return "/"
    }

    private func installSnapshotOverlay(over webView: WKWebView) {
        clearSnapshotOverlay(animated: false)
        guard let container = hostContainer,
              let snap = webView.snapshotView(afterScreenUpdates: false) else { return }
        snap.frame = webView.frame
        snap.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        snap.isUserInteractionEnabled = false
        container.addSubview(snap)
        snapshotOverlay = snap
    }

    private func clearSnapshotOverlay(animated: Bool) {
        guard let overlay = snapshotOverlay else { return }
        snapshotOverlay = nil
        guard animated else {
            overlay.removeFromSuperview()
            return
        }
        UIView.animate(withDuration: 0.16, animations: {
            overlay.alpha = 0
        }, completion: { _ in
            overlay.removeFromSuperview()
        })
    }

    private func isSameDemoOrigin(_ url: URL) -> Bool {
        #if DEBUG
        if let live = debugLiveServerURL {
            return live.contains(url)
        }
        #endif
        guard let session else { return false }
        return url.scheme?.lowercased() == "http" &&
            url.host == "127.0.0.1" &&
            url.port == session.port
    }

    private func configureImpHostBridge(
        for session: EmbeddedDemoSession,
        in webView: WKWebView,
        rotateEventChannel: Bool
    ) {
        guard let serverURL = try? NormalizedServerURL.parse(
            session.baseURL.absoluteString,
            requireExplicitScheme: true
        ) else {
            return
        }
        configureImpHostBridge(for: serverURL, in: webView, rotateEventChannel: rotateEventChannel)
    }

    private func configureImpHostBridge(
        for serverURL: NormalizedServerURL,
        in webView: WKWebView,
        rotateEventChannel: Bool
    ) {
        let demoCapabilities = liveActivityManager.capabilities(
            extending: ImpromptuConstants.impHostDemoCapabilities
        )
        if demoServerURL != serverURL || impHostGate == nil {
            demoServerURL = serverURL
            impHostGate = ImpHostGate(
                pairedServer: serverURL,
                capabilities: demoCapabilities,
                isDemoContext: true
            )
        } else {
            impHostGate?.capabilities = demoCapabilities
        }
        if rotateEventChannel || eventChannel.isEmpty || eventToken.isEmpty {
            eventChannel = "__imp_host_ev_\(UUID().uuidString.replacingOccurrences(of: "-", with: ""))"
            eventToken = "\(UUID().uuidString)\(UUID().uuidString)"
        }
        let source = ImpHostScripts.makeBootstrapScript(
            pairedServer: serverURL,
            eventChannel: eventChannel,
            eventToken: eventToken,
            initialInsets: latestInsets,
            enableOfflineBootGuard: false,
            capabilities: demoCapabilities,
            isDemoContext: true,
            initialConstraints: latestConstraints
        )
        let ucc = webView.configuration.userContentController
        ucc.removeAllUserScripts()
        ucc.addUserScript(WKUserScript(
            source: source,
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))
        ucc.addUserScript(WKUserScript(
            source: NativeIntakeScripts.makeBootstrapScript(for: serverURL),
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))
    }

    private func resolveLandingURL(
        for session: EmbeddedDemoSession,
        deepLink: LiveActivityDeepLink?
    ) -> URL {
        guard let deepLink,
              let serverURL = demoServerURL ?? (try? NormalizedServerURL.parse(
                  session.baseURL.absoluteString,
                  requireExplicitScheme: true
              )),
              let routedURL = LiveActivityDeepLinkRouter.workbenchEntryURL(
                  for: serverURL,
                  link: deepLink
              ),
              isSameDemoOrigin(routedURL) else {
            return session.initialURL
        }
        return routedURL
    }

    private func startDemoLiveActivityIfNeeded(forEpoch epoch: UInt64, restartIfActive: Bool) {
        demoLiveActivityStartTask?.cancel()
        demoLiveActivityStartTask = nil
        guard liveActivityManager.isSupported else { return }
        demoLiveActivityStartTask = Task { @MainActor [weak self] in
            guard let self, !Task.isCancelled, self.isActive, self.sessionEpoch == epoch else { return }
            if !restartIfActive {
                let current = await self.liveActivityManager.currentStatus()
                guard !Task.isCancelled, self.isActive, self.sessionEpoch == epoch else { return }
                if current.active && current.isDemo {
                    self.demoLiveActivityStartTask = nil
                    return
                }
            }
            let started = await self.liveActivityManager.startDemoSimulation(
                workspaceLabel: ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
                autoCycleIntervalSeconds: Self.defaultLiveActivityCycleSeconds
            )
            // If Demo Mode closed while ActivityKit was starting, immediately clean up.
            if started.active && !self.isActive {
                await self.liveActivityManager.handleDemoExit()
            }
            if self.sessionEpoch == epoch {
                self.demoLiveActivityStartTask = nil
            }
        }
    }

    @discardableResult
    private func dispatchDemoEvent(kind: String, payload: JSONValue) -> Bool {
        guard let wv = webView,
              let currentURL = wv.url,
              isSameDemoOrigin(currentURL),
              !eventChannel.isEmpty,
              !eventToken.isEmpty,
              let serverURL = demoServerURL,
              serverURL.allowsImpHost(for: currentURL) else {
            return false
        }
        let args: [String: Any] = [
            "channel": eventChannel,
            "token": eventToken,
            "kind": kind,
            "payload": payload.toFoundation(),
        ]
        let script = """
        window.dispatchEvent(new CustomEvent(channel, { detail: { token: token, kind: kind, payload: payload } }));
        """
        wv.callAsyncJavaScript(script, arguments: args, in: nil, in: .page, completionHandler: nil)
        return true
    }

    private func applyInsetsIfLoaded() {
        guard let wv = webView,
              let currentURL = wv.url,
              isSameDemoOrigin(currentURL) else { return }
        let hostHeight = Double(wv.bounds.height)
        if dispatchDemoEvent(kind: "insets", payload: latestInsets.toEventJSONValue(hostHeight: hostHeight)) {
            return
        }
        let script = """
        const root = document.documentElement;
        if (root) {
          root.setAttribute('data-imp-host', 'ios');
          root.setAttribute('data-imp-host-kb', String(keyboard));
          root.setAttribute('data-imp-host-height', String(hostHeight));
          root.style.setProperty('--imp-inset-top', top + 'px');
          root.style.setProperty('--imp-inset-right', right + 'px');
          root.style.setProperty('--imp-inset-bottom', bottom + 'px');
          root.style.setProperty('--imp-inset-left', left + 'px');
          const vv = window.visualViewport;
          const unzoomed = !vv || Math.abs((vv.scale || 1) - 1) < 0.05;
          const vh = window.innerHeight || root.clientHeight || 0;
          const layoutShrink = unzoomed && hostHeight > 0 && vh > 0 && hostHeight - vh > 2
            ? hostHeight - vh
            : 0;
          const effectiveKb = keyboard > 0 ? Math.max(0, Math.round(keyboard - layoutShrink)) : 0;
          root.style.setProperty('--imp-inset-kb', effectiveKb + 'px');
          const vvPan = Boolean(vv && ((vv.offsetTop || 0) > 0 || (vv.offsetLeft || 0) > 0));
          if ((!vv || vv.scale <= 1.01) && (window.scrollX !== 0 || window.scrollY !== 0 || vvPan)) {
            window.scrollTo(0, 0);
          }
          window.dispatchEvent(new Event('resize'));
        }
        """
        wv.callAsyncJavaScript(
            script,
            arguments: [
                "top": latestInsets.top,
                "right": latestInsets.right,
                "bottom": latestInsets.bottom,
                "left": latestInsets.left,
                "keyboard": latestInsets.keyboard,
                "hostHeight": hostHeight,
            ],
            in: nil,
            in: .page,
            completionHandler: nil
        )
    }

    private func applyConstraintsIfLoaded() {
        guard let wv = webView,
              let currentURL = wv.url,
              isSameDemoOrigin(currentURL) else { return }
        if dispatchDemoEvent(kind: "constraints", payload: latestConstraints.toJSONValue()) {
            return
        }
        let script = """
        const root = document.documentElement;
        if (root) {
          if (lowPower) root.setAttribute('data-low-power', 'true');
          else root.removeAttribute('data-low-power');
          if (lowData) root.setAttribute('data-low-data', 'true');
          else root.removeAttribute('data-low-data');
        }
        """
        wv.callAsyncJavaScript(
            script,
            arguments: [
                "lowData": latestConstraints.lowData,
                "lowPower": latestConstraints.lowPower,
            ],
            in: nil,
            in: .page,
            completionHandler: nil
        )
    }
}

private extension Optional where Wrapped == Bool {
    func unwrap(or fallback: Bool) -> Bool {
        self ?? fallback
    }
}
