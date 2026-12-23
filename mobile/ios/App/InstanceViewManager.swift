import Foundation
import ImpromptuIOSCore
import UIKit
import UIKit.UIGestureRecognizerSubclass
import WebKit

/// Passive, non-cancelling gesture recognizer that records real user touches on a Zone B
/// `WKWebView` so `openExternal`, `share.out`, and `offline.clearShellCache` stay gesture-gated.
final class TouchActivationRecognizer: UIGestureRecognizer {
    private let onTouch: () -> Void

    init(onTouch: @escaping () -> Void) {
        self.onTouch = onTouch
        super.init(target: nil, action: nil)
        cancelsTouchesInView = false
        delaysTouchesBegan = false
        delaysTouchesEnded = false
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        onTouch()
        state = .failed
    }

    override func canPrevent(_ preventedGestureRecognizer: UIGestureRecognizer) -> Bool {
        false
    }

    override func canBePrevented(by preventingGestureRecognizer: UIGestureRecognizer) -> Bool {
        false
    }
}

/// Hidden, JS-disabled `WKWebView` sharing a pairing's `WKWebsiteDataStore(forIdentifier:)`
/// to ensure `<base_url>/shell.html?v=<ui_version>` is stored in WebKit's top-level document
/// HTTP cache when a WebKit release does not reuse a `fetch`-warmed HTML entry (§3.3).
@MainActor
final class HiddenShellHTMLWarmer: NSObject, WKNavigationDelegate {
    private var webView: WKWebView?
    private var targetURL: URL?
    private var timeoutTask: Task<Void, Never>?
    private var completion: ((Bool) -> Void)?

    func warm(
        shellURL: URL,
        dataStore: WKWebsiteDataStore,
        timeoutSeconds: TimeInterval = 5.0,
        completion: @escaping (Bool) -> Void
    ) {
        cancel()
        let config = WKWebViewConfiguration()
        config.websiteDataStore = dataStore
        let prefs = WKWebpagePreferences()
        prefs.allowsContentJavaScript = false
        config.defaultWebpagePreferences = prefs

        let view = WKWebView(frame: .zero, configuration: config)
        view.isHidden = true
        view.navigationDelegate = self
        self.webView = view
        self.targetURL = shellURL
        self.completion = completion

        let request = URLRequest(
            url: shellURL,
            cachePolicy: .useProtocolCachePolicy,
            timeoutInterval: timeoutSeconds
        )
        view.load(request)

        timeoutTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(timeoutSeconds * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.finish(false)
        }
    }

    func cancel() {
        finish(false)
    }

    private func finish(_ succeeded: Bool) {
        timeoutTask?.cancel()
        timeoutTask = nil
        if let view = webView {
            view.navigationDelegate = nil
            view.stopLoading()
            view.removeFromSuperview()
            webView = nil
        }
        targetURL = nil
        let cb = completion
        completion = nil
        cb?(succeeded)
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        // Allow strictly the exact top-level shell URL (reject redirects and subframes).
        guard navigationAction.targetFrame?.isMainFrame == true,
              navigationAction.request.url?.absoluteString == targetURL?.absoluteString else {
            decisionHandler(.cancel)
            finish(false)
            return
        }
        decisionHandler(.allow)
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void
    ) {
        guard navigationResponse.isForMainFrame,
              let http = navigationResponse.response as? HTTPURLResponse,
              http.statusCode == 200 else {
            decisionHandler(.cancel)
            finish(false)
            return
        }
        let contentType = (http.value(forHTTPHeaderField: "Content-Type") ?? "").lowercased()
        let cacheControl = (http.value(forHTTPHeaderField: "Cache-Control") ?? "").lowercased()
        let pragma = (http.value(forHTTPHeaderField: "Pragma") ?? "").lowercased()
        let vary = (http.value(forHTTPHeaderField: "Vary") ?? "").lowercased()
        if !contentType.contains("text/html")
            || cacheControl.contains("no-store")
            || pragma.contains("no-cache")
            || vary.contains("*")
            || vary.contains("cookie") {
            decisionHandler(.cancel)
            finish(false)
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        finish(true)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        finish(false)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        finish(false)
    }
}

/// Bridges `PairingCoordinator`'s Tier 3 operations onto `WKWebsiteDataStore(forIdentifier:)`.
final class WebKitPartitionManager: WebDataPartitionManaging, @unchecked Sendable {
    private let lock = NSLock()
    private weak var manager: InstanceViewManager?

    func attach(manager: InstanceViewManager) {
        lock.lock()
        self.manager = manager
        lock.unlock()
    }

    private func currentManager() -> InstanceViewManager? {
        lock.lock()
        defer { lock.unlock() }
        return manager
    }

    func detachAndDeallocateWebView(pairingId: String) async {
        let mgr = currentManager()
        await MainActor.run {
            mgr?.destroySlot(pairingId: pairingId)
        }
        // Yield once so WebKit releases the retired WKWebView's data-store reference.
        await Task.yield()
    }

    @MainActor
    func clearHTTPCache(uuid: UUID) async {
        let store = WKWebsiteDataStore(forIdentifier: uuid)
        let types: Set<String> = [
            WKWebsiteDataTypeDiskCache,
            WKWebsiteDataTypeMemoryCache,
        ]
        await store.removeData(ofTypes: types, modifiedSince: .distantPast)
    }

    @MainActor
    func removeDataStore(uuid: UUID) async throws {
        try await WKWebsiteDataStore.remove(forIdentifier: uuid)
    }

    @MainActor
    func removeAllWebsiteData(uuid: UUID) async {
        let store = WKWebsiteDataStore(forIdentifier: uuid)
        await store.removeData(
            ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(),
            modifiedSince: .distantPast
        )
    }
}

@MainActor
protocol InstanceViewManagerDelegate: AnyObject {
    func instanceViewManager(_ manager: InstanceViewManager, openExternal url: URL) async -> Bool
    func instanceViewManager(_ manager: InstanceViewManager, shareOutTitle title: String?, text: String?, url: URL?) async -> Bool
    func instanceViewManager(_ manager: InstanceViewManager, triggerHaptic kind: HapticKind)
    func instanceViewManagerDidRequestSwitcher(_ manager: InstanceViewManager)
    func instanceViewManager(_ manager: InstanceViewManager, didFallback pairingId: String, reason: FallbackReason, registry: InstanceRegistry, revoked: Bool)
    func instanceViewManager(_ manager: InstanceViewManager, didUpdateRegistry registry: InstanceRegistry)
    func instanceViewManager(_ manager: InstanceViewManager, didSignOut pairingId: String, result: DisconnectResult)
    func instanceViewManagerCurrentEnvironment(_ manager: InstanceViewManager) -> NetworkEnvironment
    func instanceViewManagerCurrentInsets(_ manager: InstanceViewManager) -> SafeInsets
}

/// Outcome returned when `InstanceViewManager.openOffline` finishes its masked boot attempt.
enum OfflineOpenOutcome {
    case opened
    case fallback(reason: FallbackReason, registry: InstanceRegistry)
}

/// One isolated Zone B `InstanceView` bound to a single `pairing_id` and `WKWebsiteDataStore(forIdentifier:)`.
@MainActor
final class InstanceWebViewSlot: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandlerWithReply {
    let pairingId: String
    let pairingUUID: UUID
    let serverURL: NormalizedServerURL
    let containerView: UIView

    private let loadingMask: UIView
    private let spinner: UIActivityIndicatorView
    private let warmer = HiddenShellHTMLWarmer()
    private var webView: WKWebView?
    private var gate: ImpHostGate
    private var eventChannel: String
    private var eventToken: String
    private var isOfflineBootActive = false
    private var hasCompletedOnlineLoad = false
    private var watchdogTask: Task<Void, Never>?
    private var refreshTimerTask: Task<Void, Never>?
    private var pendingOfflineOpen: CheckedContinuation<OfflineOpenOutcome, Never>?
    private weak var owner: InstanceViewManager?

    init(
        pairingId: String,
        pairingUUID: UUID,
        serverURL: NormalizedServerURL,
        initialInsets: SafeInsets,
        owner: InstanceViewManager
    ) {
        self.pairingId = pairingId
        self.pairingUUID = pairingUUID
        self.serverURL = serverURL
        self.gate = ImpHostGate(pairedServer: serverURL)
        self.eventChannel = "__imp_host_ev_\(UUID().uuidString.replacingOccurrences(of: "-", with: ""))"
        self.eventToken = UUID().uuidString.replacingOccurrences(of: "-", with: "")
        self.owner = owner

        let launchSurface = UIColor(named: "LaunchBackground") ?? .systemBackground
        self.containerView = UIView(frame: .zero)
        self.containerView.backgroundColor = launchSurface

        self.loadingMask = UIView(frame: .zero)
        self.loadingMask.backgroundColor = launchSurface
        self.loadingMask.isHidden = true
        self.loadingMask.translatesAutoresizingMaskIntoConstraints = false

        self.spinner = UIActivityIndicatorView(style: .medium)
        self.spinner.translatesAutoresizingMaskIntoConstraints = false
        self.loadingMask.addSubview(self.spinner)

        super.init()

        let config = WKWebViewConfiguration()
        config.websiteDataStore = WKWebsiteDataStore(forIdentifier: pairingUUID)
        config.allowsInlineMediaPlayback = true
        config.mediaTypesRequiringUserActionForPlayback = [.audio, .video]
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        let pagePrefs = WKWebpagePreferences()
        pagePrefs.allowsContentJavaScript = true
        config.defaultWebpagePreferences = pagePrefs

        let ucc = WKUserContentController()
        ucc.addScriptMessageHandler(
            WeakScriptMessageHandlerWithReply(delegate: self),
            contentWorld: .page,
            name: ImpromptuConstants.impHostHandlerName
        )
        config.userContentController = ucc

        let wv = WKWebView(frame: .zero, configuration: config)
        wv.translatesAutoresizingMaskIntoConstraints = false
        wv.navigationDelegate = self
        wv.uiDelegate = self
        wv.allowsBackForwardNavigationGestures = false
        wv.scrollView.contentInsetAdjustmentBehavior = .never
        wv.isOpaque = false
        wv.backgroundColor = launchSurface
        wv.scrollView.backgroundColor = launchSurface
        #if DEBUG
        wv.isInspectable = true
        #endif

        let touchRecognizer = TouchActivationRecognizer { [weak self] in
            self?.gate.recordUserActivation(at: ProcessInfo.processInfo.systemUptime)
        }
        wv.addGestureRecognizer(touchRecognizer)

        self.webView = wv
        installBootstrapScript(initialInsets: initialInsets, enableOfflineBootGuard: false)

        containerView.addSubview(wv)
        containerView.addSubview(loadingMask)
        NSLayoutConstraint.activate([
            wv.topAnchor.constraint(equalTo: containerView.topAnchor),
            wv.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            wv.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            wv.bottomAnchor.constraint(equalTo: containerView.bottomAnchor),
            loadingMask.topAnchor.constraint(equalTo: containerView.topAnchor),
            loadingMask.leadingAnchor.constraint(equalTo: containerView.leadingAnchor),
            loadingMask.trailingAnchor.constraint(equalTo: containerView.trailingAnchor),
            loadingMask.bottomAnchor.constraint(equalTo: containerView.bottomAnchor),
            spinner.centerXAnchor.constraint(equalTo: loadingMask.centerXAnchor),
            spinner.centerYAnchor.constraint(equalTo: loadingMask.centerYAnchor),
        ])
    }

    var isWarmOnline: Bool {
        hasCompletedOnlineLoad && !isOfflineBootActive && webView != nil
    }

    func injectSessionCookie(_ session: SessionMintResult) async {
        guard let cookie = session.cookie.makeHTTPCookie(),
              let store = webView?.configuration.websiteDataStore else {
            return
        }
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            store.httpCookieStore.setCookie(cookie) {
                continuation.resume()
            }
        }
        scheduleSilentSessionRefresh(expiresAtMs: session.expiresAtMs)
    }

    func loadOnline(
        entryURL: URL,
        proxyHeaders: [String: String],
        insets: SafeInsets,
        route: InstanceRoute?,
        reuseIfWarm: Bool
    ) {
        cancelWatchdog()
        if reuseIfWarm, isWarmOnline {
            setLoadingMask(visible: false)
            if let route {
                emitEvent(kind: "deepLink", payload: route.toJSONValue())
            }
            return
        }
        isOfflineBootActive = false
        hasCompletedOnlineLoad = false
        gate.activationGate.reset()
        installBootstrapScript(initialInsets: insets, enableOfflineBootGuard: false)
        setLoadingMask(visible: false)

        var request = URLRequest(url: entryURL, cachePolicy: .useProtocolCachePolicy)
        for (name, value) in PairingCredentials.sanitizeProxyHeaders(proxyHeaders) {
            request.setValue(value, forHTTPHeaderField: name)
        }
        webView?.load(request)
    }

    func loadOffline(
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        insets: SafeInsets,
        fallbackRegistry: InstanceRegistry
    ) async -> OfflineOpenOutcome {
        if let prior = pendingOfflineOpen {
            pendingOfflineOpen = nil
            prior.resume(returning: .fallback(reason: .offlineBootLatched, registry: fallbackRegistry))
        }
        return await withCheckedContinuation { continuation in
            self.pendingOfflineOpen = continuation
            self.startOfflineRequest(shellURL: shellURL, timeoutSeconds: timeoutSeconds, insets: insets)
        }
    }

    private func startOfflineRequest(shellURL: URL, timeoutSeconds: TimeInterval, insets: SafeInsets) {
        cancelWatchdog()
        isOfflineBootActive = true
        hasCompletedOnlineLoad = false
        gate.activationGate.reset()
        installBootstrapScript(initialInsets: insets, enableOfflineBootGuard: true)
        setLoadingMask(visible: true)

        let request = URLRequest(
            url: shellURL,
            cachePolicy: .returnCacheDataDontLoad,
            timeoutInterval: timeoutSeconds
        )
        webView?.load(request)
        scheduleWatchdog(seconds: timeoutSeconds, isProvisional: true)
    }

    func cancelInFlightWarm() {
        warmer.cancel()
    }

    func warmTopLevelShellHTML(uiVersion: String) {
        guard let shellURL = serverURL.offlineShellURL(warmedUIVersion: uiVersion),
              let store = webView?.configuration.websiteDataStore else {
            return
        }
        warmer.warm(shellURL: shellURL, dataStore: store) { _ in }
    }

    func emitEvent(kind: String, payload: JSONValue?) {
        guard let webView,
              let currentURL = webView.url,
              serverURL.allowsImpHost(for: currentURL) else {
            return
        }
        var args: [String: Any] = [
            "channel": eventChannel,
            "token": eventToken,
            "kind": kind,
        ]
        if let payload {
            args["payload"] = payload.toFoundation()
        } else {
            args["payload"] = NSNull()
        }
        let script = """
        window.dispatchEvent(new CustomEvent(channel, { detail: { token: token, kind: kind, payload: payload } }));
        """
        webView.callAsyncJavaScript(script, arguments: args, in: nil, in: .page) { _ in }
    }

    func teardown(fallbackRegistry: InstanceRegistry = .empty) {
        cancelWatchdog()
        refreshTimerTask?.cancel()
        refreshTimerTask = nil
        warmer.cancel()
        if let pending = pendingOfflineOpen {
            pendingOfflineOpen = nil
            pending.resume(returning: .fallback(reason: .offlineShellFailed, registry: fallbackRegistry))
        }
        if let wv = webView {
            wv.stopLoading()
            wv.navigationDelegate = nil
            wv.uiDelegate = nil
            let ucc = wv.configuration.userContentController
            ucc.removeScriptMessageHandler(forName: ImpromptuConstants.impHostHandlerName, contentWorld: .page)
            ucc.removeAllUserScripts()
            wv.removeFromSuperview()
            webView = nil
        }
        containerView.removeFromSuperview()
    }

    private func installBootstrapScript(initialInsets: SafeInsets, enableOfflineBootGuard: Bool) {
        guard let ucc = webView?.configuration.userContentController else { return }
        eventChannel = "__imp_host_ev_\(UUID().uuidString.replacingOccurrences(of: "-", with: ""))"
        eventToken = UUID().uuidString.replacingOccurrences(of: "-", with: "")
        ucc.removeAllUserScripts()
        let source = ImpHostScripts.makeBootstrapScript(
            pairedServer: serverURL,
            eventChannel: eventChannel,
            eventToken: eventToken,
            initialInsets: initialInsets,
            enableOfflineBootGuard: enableOfflineBootGuard
        )
        let script = WKUserScript(
            source: source,
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        )
        ucc.addUserScript(script)
    }

    private func setLoadingMask(visible: Bool) {
        loadingMask.isHidden = !visible
        if visible {
            spinner.startAnimating()
        } else {
            spinner.stopAnimating()
        }
    }

    private func cancelWatchdog() {
        watchdogTask?.cancel()
        watchdogTask = nil
    }

    private func scheduleWatchdog(seconds: TimeInterval, isProvisional: Bool) {
        cancelWatchdog()
        watchdogTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(max(0.1, seconds) * 1_000_000_000))
            guard !Task.isCancelled, let self else { return }
            await self.owner?.handleBootEvent(for: self) { machine in
                isProvisional ? machine.provisionalWatchdogFired() : machine.readyWatchdogFired()
            }
        }
    }

    private func scheduleSilentSessionRefresh(expiresAtMs: Int64) {
        refreshTimerTask?.cancel()
        let now = EpochClock.nowMs()
        let delayMs = max(5_000, expiresAtMs - now - ImpromptuConstants.sessionRefreshLeewayMs)
        refreshTimerTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            guard !Task.isCancelled, let self else { return }
            await self.owner?.performSilentSessionRefresh(for: self)
        }
    }

    func applyTransition(_ transition: OfflineBootTransition, registry: InstanceRegistry, insets: SafeInsets) -> Bool {
        switch transition {
        case .none, .markNeedsRewarm, .clearOfflineShellOnly:
            return false
        case let .startReadyWatchdog(timeoutSeconds):
            scheduleWatchdog(seconds: timeoutSeconds, isProvisional: false)
            return false
        case let .revealReady(bufferedRoutes):
            cancelWatchdog()
            isOfflineBootActive = false
            setLoadingMask(visible: false)
            emitEvent(kind: "disarmOfflineGuard", payload: nil)
            for route in bufferedRoutes {
                emitEvent(kind: "deepLink", payload: route.toJSONValue())
            }
            if let pending = pendingOfflineOpen {
                pendingOfflineOpen = nil
                pending.resume(returning: .opened)
            }
            return false
        case let .reloadCachedOnce(url, _, timeoutSeconds):
            startOfflineRequest(shellURL: url, timeoutSeconds: timeoutSeconds, insets: insets)
            return false
        case let .fallbackAndClearShell(reason):
            cancelWatchdog()
            isOfflineBootActive = false
            webView?.stopLoading()
            setLoadingMask(visible: false)
            if let pending = pendingOfflineOpen {
                pendingOfflineOpen = nil
                pending.resume(returning: .fallback(reason: reason, registry: registry))
                return true // Caller of instance.open already receives the fallback response.
            }
            return false
        }
    }

    // MARK: - WKScriptMessageHandlerWithReply (imp-host-v1)

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        guard message.name == ImpromptuConstants.impHostHandlerName,
              let owner else {
            replyHandler(nil, BridgeError.encodeReplyError(code: "unauthorized_frame", message: "Bridge unavailable."))
            return
        }
        let frame = message.frameInfo.makeFrameContext(webViewURL: webView?.url)
        let isOnline = owner.currentEnvironment().isSatisfied
        let request: ImpHostRequest
        do {
            request = try gate.authorize(
                frame: frame,
                body: message.body,
                now: ProcessInfo.processInfo.systemUptime,
                isOnline: isOnline
            )
        } catch let err as BridgeError {
            replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            return
        } catch {
            replyHandler(nil, BridgeError.encodeReplyError(code: "invalid_envelope", message: "Invalid request."))
            return
        }

        Task { @MainActor [weak self, weak owner] in
            guard let self, let owner else {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: "Instance closed."))
                return
            }
            do {
                let reply = try await owner.dispatchImpHost(request, from: self)
                try reply.validate(rejectTier1Keys: true)
                replyHandler(reply.toFoundation(), nil)
            } catch let err as BridgeError {
                replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            } catch let err as AuthError {
                replyHandler(nil, BridgeError.encodeReplyError(code: "network_error", message: err.description))
            } catch {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: error.localizedDescription))
            }
        }
    }

    // MARK: - WKNavigationDelegate

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.cancel)
            return
        }
        // target="_blank" or main-frame navigation leaving (pairedOrigin, base_path) -> openExternal.
        if navigationAction.targetFrame == nil {
            decisionHandler(.cancel)
            routeExternalIfAllowed(url, navigationType: navigationAction.navigationType)
            return
        }
        guard navigationAction.targetFrame?.isMainFrame == true else {
            // Subframes (/widget_frame, /api/frame/{cap}, about:blank) never receive ImpHost.
            decisionHandler(.allow)
            return
        }
        if FrameGuard.allowsZoneBMainFrameNavigation(to: url, pairedServer: serverURL) {
            decisionHandler(.allow)
            return
        }
        decisionHandler(.cancel)
        if isOfflineBootActive {
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self) { $0.didFailProvisionalNavigation() }
            }
            return
        }
        routeExternalIfAllowed(url, navigationType: navigationAction.navigationType)
    }

    private func routeExternalIfAllowed(_ url: URL, navigationType: WKNavigationType) {
        guard let safeURL = NormalizedServerURL.validateExternalURL(url.absoluteString) else {
            return
        }
        let now = ProcessInfo.processInfo.systemUptime
        let activated = gate.activationGate.consume(at: now)
            || (UIAccessibility.isVoiceOverRunning && navigationType == .linkActivated)
        guard activated else { return }
        Task { @MainActor [weak owner] in
            guard let owner else { return }
            _ = await owner.delegate?.instanceViewManager(owner, openExternal: safeURL)
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        if isOfflineBootActive {
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self) { $0.didFinishNavigation() }
            }
        } else if let url = webView.url, serverURL.allowsImpHost(for: url) {
            hasCompletedOnlineLoad = true
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleOnlineLoadFinished(for: self)
            }
        }
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        let nsErr = error as NSError
        if nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorCancelled {
            return
        }
        if isOfflineBootActive {
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self) { $0.didFailProvisionalNavigation() }
            }
        } else {
            let classified = HTTPTransportError.classify(error)
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleOnlineLoadFailed(for: self, tlsFailed: classified.isTLSFailure)
            }
        }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        let nsErr = error as NSError
        if nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorCancelled {
            return
        }
        if isOfflineBootActive {
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self) { $0.didFailNavigation() }
            }
        }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        Task { @MainActor [weak self] in
            guard let self, let owner = self.owner else { return }
            let online = owner.currentEnvironment().isSatisfied
            if self.hasCompletedOnlineLoad {
                self.hasCompletedOnlineLoad = false
                if online {
                    webView.reload()
                } else {
                    await owner.handleOnlineLoadFailed(for: self, tlsFailed: false)
                }
                return
            }
            await owner.handleBootEvent(for: self) { $0.webContentProcessDidTerminate(isOnline: online) }
        }
    }

    // MARK: - WKUIDelegate

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url {
            routeExternalIfAllowed(url, navigationType: navigationAction.navigationType)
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
        // Allow just-in-time microphone prompt only for the paired main frame (speech2text);
        // camera is reserved strictly for Zone A QR scanning.
        let ctx = frame.makeFrameContext(webViewURL: webView.url)
        if type == .microphone, (try? FrameGuard.verifyZoneB(ctx, pairedServer: serverURL)) != nil {
            decisionHandler(.prompt)
        } else {
            decisionHandler(.deny)
        }
    }
}

/// Manages a bounded 1–2 LRU pool of isolated Zone B `InstanceView` WebViews (§2.4, §3.3, §4.4).
@MainActor
final class InstanceViewManager {
    let coordinator: PairingCoordinator
    let hostContainer: UIView
    weak var delegate: InstanceViewManagerDelegate?

    private var lru: LRUTracker<String>
    private var slots: [String: InstanceWebViewSlot] = [:]
    private(set) var activePairingId: String?

    init(
        coordinator: PairingCoordinator,
        hostContainer: UIView,
        lruCapacity: Int = ImpromptuConstants.maxInstanceViewLRUCapacity
    ) {
        self.coordinator = coordinator
        self.hostContainer = hostContainer
        self.lru = LRUTracker(capacity: lruCapacity)
    }

    func currentEnvironment() -> NetworkEnvironment {
        delegate?.instanceViewManagerCurrentEnvironment(self) ?? NetworkEnvironment(isSatisfied: false)
    }

    func currentInsets() -> SafeInsets {
        delegate?.instanceViewManagerCurrentInsets(self) ?? .zero
    }

    func openOnline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        entryURL: URL,
        session: SessionMintResult?,
        route: InstanceRoute?
    ) async {
        guard let uuid = instance.pairingUUID else { return }
        let slot = acquireSlot(pairingId: instance.pairingId, uuid: uuid, serverURL: serverURL)
        if let session {
            await slot.injectSessionCookie(session)
        }
        let proxy = await coordinator.proxyHeaders(forPairingId: instance.pairingId, serverURL: serverURL)
        activateSlot(slot)
        slot.loadOnline(
            entryURL: entryURL,
            proxyHeaders: proxy,
            insets: currentInsets(),
            route: route,
            reuseIfWarm: true
        )
    }

    func openOffline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        registry: InstanceRegistry
    ) async -> OfflineOpenOutcome {
        guard let uuid = instance.pairingUUID else {
            return .fallback(reason: .instanceNotFound, registry: registry)
        }
        let slot = acquireSlot(pairingId: instance.pairingId, uuid: uuid, serverURL: serverURL)
        activateSlot(slot)
        let outcome = await slot.loadOffline(
            shellURL: shellURL,
            timeoutSeconds: timeoutSeconds,
            insets: currentInsets(),
            fallbackRegistry: registry
        )
        if case .fallback = outcome {
            deactivateActiveSlot()
        }
        return outcome
    }

    func deactivateActiveSlot() {
        if let id = activePairingId, let slot = slots[id] {
            slot.cancelInFlightWarm()
            slot.emitEvent(kind: "pause", payload: nil)
            slot.containerView.isHidden = true
        }
        activePairingId = nil
    }

    func destroySlot(pairingId: String) {
        let key = pairingId.lowercased()
        lru.remove(key)
        if activePairingId == key {
            activePairingId = nil
        }
        if let slot = slots.removeValue(forKey: key) {
            slot.teardown()
        }
    }

    func evictIdleSlots() {
        let evicted = lru.evictAllExcept(activePairingId)
        for id in evicted {
            evictSlot(id)
        }
    }

    func updateInsets(_ insets: SafeInsets) {
        guard let id = activePairingId, let slot = slots[id] else { return }
        slot.emitEvent(kind: "insets", payload: insets.toJSONValue())
    }

    func deliverDeepLinkIfActive(pairingId: String, route: InstanceRoute) async -> Bool {
        let key = pairingId.lowercased()
        guard activePairingId == key, let slot = slots[key] else { return false }
        if await coordinator.bufferDeepLinkIfBooting(pairingId: key, route: route) {
            return true
        }
        slot.emitEvent(kind: "deepLink", payload: route.toJSONValue())
        return true
    }

    func handlePause() {
        guard let id = activePairingId, let slot = slots[id] else { return }
        slot.cancelInFlightWarm()
        slot.emitEvent(kind: "pause", payload: nil)
    }

    func handleResume(hiddenMs: Int64) async {
        guard let id = activePairingId, let slot = slots[id] else { return }
        let env = currentEnvironment()
        do {
            let outcome = try await coordinator.handleReconnectOrResume(pairingId: id, environment: env)
            switch outcome {
            case let .stayOnline(session, registry):
                if let session {
                    await slot.injectSessionCookie(session)
                }
                delegate?.instanceViewManager(self, didUpdateRegistry: registry)
                slot.emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(max(0, hiddenMs))]))
            case .stayOffline:
                slot.emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(max(0, hiddenMs))]))
            case let .fallback(reason, registry, revoked):
                deactivateActiveSlot()
                delegate?.instanceViewManager(self, didFallback: id, reason: reason, registry: registry, revoked: revoked)
            }
        } catch {
            // Preserve cached UI on transient errors.
            slot.emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(max(0, hiddenMs))]))
        }
    }

    func handleConnectivityChanged(online: Bool) async {
        guard let id = activePairingId, let slot = slots[id] else { return }
        if !online {
            slot.cancelInFlightWarm()
            slot.emitEvent(kind: "network", payload: .object(["online": .bool(false)]))
            return
        }
        do {
            let outcome = try await coordinator.handleReconnectOrResume(pairingId: id, environment: currentEnvironment())
            switch outcome {
            case let .stayOnline(session, registry):
                if let session {
                    await slot.injectSessionCookie(session)
                }
                delegate?.instanceViewManager(self, didUpdateRegistry: registry)
                slot.emitEvent(kind: "network", payload: .object(["online": .bool(true)]))
            case .stayOffline:
                break
            case let .fallback(reason, registry, revoked):
                deactivateActiveSlot()
                delegate?.instanceViewManager(self, didFallback: id, reason: reason, registry: registry, revoked: revoked)
            }
        } catch {
            // Preserve cached UI on transient errors.
        }
    }

    // MARK: - Slot Callbacks

    fileprivate func handleBootEvent(
        for slot: InstanceWebViewSlot,
        _ mutate: @escaping @Sendable (inout OfflineBootStateMachine) -> OfflineBootTransition
    ) async {
        guard let (transition, updatedRegistry) = try? await coordinator.applyBootEvent(
            pairingId: slot.pairingId,
            mutate
        ) else {
            return
        }
        let registry: InstanceRegistry
        if let updatedRegistry {
            registry = updatedRegistry
        } else {
            registry = (try? await coordinator.currentRegistry()) ?? .empty
        }
        let handledByPendingOpen = slot.applyTransition(transition, registry: registry, insets: currentInsets())
        switch transition {
        case let .fallbackAndClearShell(reason):
            if !handledByPendingOpen {
                if activePairingId == slot.pairingId {
                    deactivateActiveSlot()
                }
                delegate?.instanceViewManager(self, didFallback: slot.pairingId, reason: reason, registry: registry, revoked: false)
            }
        case .markNeedsRewarm, .clearOfflineShellOnly:
            delegate?.instanceViewManager(self, didUpdateRegistry: registry)
        case .none, .startReadyWatchdog, .revealReady, .reloadCachedOnce:
            break
        }
    }

    fileprivate func handleOnlineLoadFinished(for slot: InstanceWebViewSlot) async {
        let buffered = await coordinator.markOnlineLoadSucceeded(pairingId: slot.pairingId)
        slot.emitEvent(kind: "insets", payload: currentInsets().toJSONValue())
        for route in buffered {
            slot.emitEvent(kind: "deepLink", payload: route.toJSONValue())
        }
    }

    fileprivate func handleOnlineLoadFailed(for slot: InstanceWebViewSlot, tlsFailed: Bool) async {
        let registry = (try? await coordinator.currentRegistry()) ?? .empty
        if activePairingId == slot.pairingId {
            deactivateActiveSlot()
        }
        delegate?.instanceViewManager(
            self,
            didFallback: slot.pairingId,
            reason: tlsFailed ? .tlsFailed : .serverUnreachable,
            registry: registry,
            revoked: false
        )
    }

    fileprivate func performSilentSessionRefresh(for slot: InstanceWebViewSlot) async {
        guard activePairingId == slot.pairingId, currentEnvironment().isSatisfied else { return }
        do {
            let outcome = try await coordinator.ensureSession(pairingId: slot.pairingId, forceRefresh: false)
            await handleSessionOutcome(outcome, for: slot)
        } catch {
            // Offline/transient refresh failures never wipe cached UI or interrupt the user.
        }
    }

    @discardableResult
    private func handleSessionOutcome(_ outcome: SessionRefreshOutcome, for slot: InstanceWebViewSlot) async -> Bool {
        switch outcome {
        case let .refreshed(minted):
            await slot.injectSessionCookie(minted)
            return true
        case .stillValid:
            return true
        case let .authExpired(registry):
            if activePairingId == slot.pairingId {
                deactivateActiveSlot()
            }
            delegate?.instanceViewManager(self, didFallback: slot.pairingId, reason: .authRequired, registry: registry, revoked: false)
            return false
        case let .revoked(result):
            delegate?.instanceViewManager(self, didFallback: slot.pairingId, reason: .deviceRevoked, registry: result.registry, revoked: true)
            return false
        case let .identityMismatch(registry):
            if activePairingId == slot.pairingId {
                deactivateActiveSlot()
            }
            delegate?.instanceViewManager(self, didFallback: slot.pairingId, reason: .identityMismatch, registry: registry, revoked: false)
            return false
        }
    }

    fileprivate func dispatchImpHost(_ request: ImpHostRequest, from slot: InstanceWebViewSlot) async throws -> JSONValue {
        switch request {
        case .authGetSessionState:
            let state = await coordinator.sessionState(forPairingId: slot.pairingId)
            return state.toJSONValue()

        case .authRefreshSession:
            let outcome = try await coordinator.ensureSession(pairingId: slot.pairingId, forceRefresh: true)
            let ok = await handleSessionOutcome(outcome, for: slot)
            return .object(["refreshed": .bool(ok)])

        case .authSignOut:
            let result = try await coordinator.disconnect(pairingId: slot.pairingId, attemptServerRevoke: true)
            delegate?.instanceViewManager(self, didSignOut: slot.pairingId, result: result)
            return .object(["ok": .bool(true)])

        case .pushGetStatus:
            return .object(["status": .string("unsupported")])

        case .pushEnable:
            return .object(["enabled": .bool(false)])

        case .pushDisable:
            return .object(["ok": .bool(true)])

        case let .shareOut(title, text, url):
            let shared = await delegate?.instanceViewManager(self, shareOutTitle: title, text: text, url: url) ?? false
            return .object(["shared": .bool(shared)])

        case let .hapticsTrigger(kind):
            delegate?.instanceViewManager(self, triggerHaptic: kind)
            return .object(["ok": .bool(true)])

        case .offlineGetWarmPolicy:
            let policy = try await coordinator.warmPolicy(forPairingId: slot.pairingId, environment: currentEnvironment())
            return policy.toJSONValue()

        case let .offlineReportWarm(report):
            // Ensure top-level HTML entry is also cached in WebKit's navigation cache (§3.3).
            let env = currentEnvironment()
            if activePairingId == slot.pairingId, env.isSatisfied, !env.isLowStorage {
                slot.warmTopLevelShellHTML(uiVersion: report.uiVersion)
            }
            let registry = try await coordinator.recordWarm(pairingId: slot.pairingId, report: report)
            delegate?.instanceViewManager(self, didUpdateRegistry: registry)
            return .object(["ok": .bool(true)])

        case let .offlineReportShellState(status, uiVersion, reason):
            await handleBootEvent(for: slot) {
                $0.handleShellState(status: status, uiVersion: uiVersion, reason: reason)
            }
            return .object(["ok": .bool(true)])

        case let .offlineReportQueuedCount(count):
            let registry = try await coordinator.recordQueuedCount(pairingId: slot.pairingId, count: count)
            delegate?.instanceViewManager(self, didUpdateRegistry: registry)
            return .object(["ok": .bool(true)])

        case .offlineClearShellCache:
            let registry = try await coordinator.clearShellCache(pairingId: slot.pairingId)
            delegate?.instanceViewManager(self, didUpdateRegistry: registry)
            return .object(["ok": .bool(true)])

        case let .openExternal(url):
            let opened = await delegate?.instanceViewManager(self, openExternal: url) ?? false
            return .object(["opened": .bool(opened)])

        case .openInstanceSwitcher:
            delegate?.instanceViewManagerDidRequestSwitcher(self)
            return .object(["ok": .bool(true)])
        }
    }

    // MARK: - LRU Helpers

    private func acquireSlot(pairingId: String, uuid: UUID, serverURL: NormalizedServerURL) -> InstanceWebViewSlot {
        let key = pairingId.lowercased()
        let evicted = lru.touch(key)
        for id in evicted {
            evictSlot(id)
        }
        if let existing = slots[key], existing.serverURL == serverURL {
            return existing
        }
        if let stale = slots.removeValue(forKey: key) {
            stale.teardown()
        }
        let slot = InstanceWebViewSlot(
            pairingId: key,
            pairingUUID: uuid,
            serverURL: serverURL,
            initialInsets: currentInsets(),
            owner: self
        )
        slot.containerView.translatesAutoresizingMaskIntoConstraints = false
        slot.containerView.isHidden = true
        hostContainer.addSubview(slot.containerView)
        NSLayoutConstraint.activate([
            slot.containerView.topAnchor.constraint(equalTo: hostContainer.topAnchor),
            slot.containerView.leadingAnchor.constraint(equalTo: hostContainer.leadingAnchor),
            slot.containerView.trailingAnchor.constraint(equalTo: hostContainer.trailingAnchor),
            slot.containerView.bottomAnchor.constraint(equalTo: hostContainer.bottomAnchor),
        ])
        slots[key] = slot
        return slot
    }

    private func activateSlot(_ slot: InstanceWebViewSlot) {
        if let prevId = activePairingId, prevId != slot.pairingId, let prev = slots[prevId] {
            prev.cancelInFlightWarm()
            prev.emitEvent(kind: "pause", payload: nil)
            prev.containerView.isHidden = true
        }
        activePairingId = slot.pairingId
        slot.containerView.isHidden = false
        hostContainer.bringSubviewToFront(slot.containerView)
        slot.emitEvent(kind: "insets", payload: currentInsets().toJSONValue())
    }

    private func evictSlot(_ pairingId: String) {
        guard let slot = slots.removeValue(forKey: pairingId) else { return }
        if activePairingId == pairingId {
            activePairingId = nil
        }
        // Evicting an idle WebView cancels any in-flight warm and NEVER deletes its
        // persistent WKWebsiteDataStore partition or offline_shell record (§2.4).
        slot.teardown()
        Task { [coordinator] in
            await coordinator.markWebViewEvicted(pairingId: pairingId)
        }
    }
}
