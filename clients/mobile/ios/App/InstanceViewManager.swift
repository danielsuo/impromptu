import Foundation
import ImpromptuIOSCore
import UIKit
import UIKit.UIGestureRecognizerSubclass
import WebKit

/// Passive, non-cancelling gesture recognizer that records real user touches and hardware
/// keyboard presses (e.g. iPad `Cmd+Enter`) on a Zone B `WKWebView` so `openExternal` and
/// `offline.clearShellCache` stay gesture-gated.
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

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent) {
        if presses.contains(where: { $0.key != nil }) {
            onTouch()
        }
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
    func instanceViewManager(_ manager: InstanceViewManager, didUpdateStatusBar appearance: StatusBarAppearance?)
    func instanceViewManagerDidRequestSwitcher(_ manager: InstanceViewManager)
    /// The active slot's page asked to show, move, or hide the embedded Servers view. `sourceView`
    /// is the web view whose viewport `spec` is measured in. Returns whether it was applied.
    func instanceViewManager(
        _ manager: InstanceViewManager,
        setSwitcherFrame spec: SwitcherFrameSpec,
        from pairingId: String,
        sourceView: UIView
    ) -> Bool
    func instanceViewManager(
        _ manager: InstanceViewManager,
        performSwitcherAction action: SwitcherHostAction,
        from pairingId: String
    ) -> Bool
    /// The slot's page was replaced, crashed, or evicted, so an embed it requested is stale.
    func instanceViewManager(_ manager: InstanceViewManager, didLosePageFor pairingId: String)
    func instanceViewManager(_ manager: InstanceViewManager, didDetachActiveSlot pairingId: String)
    func instanceViewManager(_ manager: InstanceViewManager, didFallback pairingId: String, reason: FallbackReason, registry: InstanceRegistry, revoked: Bool)
    func instanceViewManager(_ manager: InstanceViewManager, didUpdateRegistry registry: InstanceRegistry)
    func instanceViewManager(_ manager: InstanceViewManager, didSignOut pairingId: String, result: DisconnectResult)
    func instanceViewManagerCurrentEnvironment(_ manager: InstanceViewManager) -> NetworkEnvironment
}

/// Outcome returned when a masked cached-shell boot attempt (`openOffline` / `beginOptimisticOpen`) settles.
enum OfflineOpenOutcome {
    case opened
    case fallback(reason: FallbackReason, registry: InstanceRegistry)
    case cancelled
}

/// Loaded mode of a paused Zone B slot eligible for instant reload-free resume from Zone A.
enum WarmResumeMode: Equatable {
    case online
    case offline
}

/// One isolated Zone B `InstanceView` bound to a single `pairing_id` and `WKWebsiteDataStore(forIdentifier:)`.
@MainActor
final class InstanceWebViewSlot: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandlerWithReply {
    let pairingId: String
    let pairingUUID: UUID
    let serverURL: NormalizedServerURL
    let isDemoContext: Bool
    let containerView: UIView
    fileprivate(set) var instanceId: String
    fileprivate(set) var workspaceLabel: String
    fileprivate(set) var serverVersion: String?

    private let loadingMask: UIView
    private let spinner: UIActivityIndicatorView
    private let warmer = HiddenShellHTMLWarmer()
    private let scrollPinner = PinnedWebViewScrollDelegate()
    private var webView: WKWebView?
    private var gate: ImpHostGate
    private var eventChannel: String
    private var eventToken: String
    private var isOfflineBootActive = false
    private(set) var isOptimisticBootActive = false
    private(set) var isBootCancelled = false
    private(set) var bootGeneration: UInt64?
    private(set) var scriptBootGeneration: UInt64?
    private(set) var statusBarAppearance: StatusBarAppearance?
    private var latestConstraints: HostConstraints
    private var scriptOfflineGuardEnabled = false
    private(set) var loadedFromCachedShell = false
    private var hasCompletedOnlineLoad = false
    private(set) var loadedUIVersion: String?
    private var nativeIntakeState = NativeIntakeSlotState()
    private var isPaused = false
    private var watchdogTask: Task<Void, Never>?
    private var refreshTimerTask: Task<Void, Never>?
    private var pendingOfflineOpen: CheckedContinuation<OfflineOpenOutcome, Never>?
    private var completedOfflineOutcome: (generation: UInt64, outcome: OfflineOpenOutcome)?
    private weak var owner: InstanceViewManager?

    init(
        pairingId: String,
        pairingUUID: UUID,
        instanceId: String,
        workspaceLabel: String,
        serverURL: NormalizedServerURL,
        capabilities: [String],
        initialConstraints: HostConstraints = .none,
        dataStore: WKWebsiteDataStore? = nil,
        isDemoContext: Bool = false,
        owner: InstanceViewManager
    ) {
        self.pairingId = pairingId
        self.pairingUUID = pairingUUID
        self.instanceId = instanceId
        self.workspaceLabel = workspaceLabel
        self.serverURL = serverURL
        self.isDemoContext = isDemoContext
        self.gate = ImpHostGate(
            pairedServer: serverURL,
            capabilities: capabilities,
            isDemoContext: isDemoContext
        )
        self.eventChannel = "__imp_host_ev_\(UUID().uuidString.replacingOccurrences(of: "-", with: ""))"
        self.eventToken = UUID().uuidString.replacingOccurrences(of: "-", with: "")
        self.latestConstraints = initialConstraints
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
        let config = WebViewShell.makeConfiguration(
            dataStore: dataStore ?? WKWebsiteDataStore(forIdentifier: pairingUUID),
            userContentController: ucc
        )
        let wv = WebViewShell.makeWebView(
            configuration: config,
            surfaceColor: launchSurface,
            navigationDelegate: self,
            uiDelegate: self,
            scrollPinner: scrollPinner,
            allowsBackForwardNavigationGestures: true
        )

        let touchRecognizer = TouchActivationRecognizer { [weak self] in
            self?.gate.recordUserActivation(at: ProcessInfo.processInfo.systemUptime)
        }
        wv.addGestureRecognizer(touchRecognizer)

        self.webView = wv
        installBootstrapScript(enableOfflineBootGuard: false)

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

    var warmResumeMode: WarmResumeMode? {
        guard !isBootCancelled,
              !isOfflineBootActive,
              !isOptimisticBootActive,
              let webView,
              let currentURL = webView.url,
              serverURL.allowsImpHost(for: currentURL) else {
            return nil
        }
        if hasCompletedOnlineLoad {
            return .online
        }
        if loadedFromCachedShell {
            return .offline
        }
        return nil
    }

    func resumeWarm(isOnline: Bool) {
        setLoadingMask(visible: false)
        if isPaused {
            emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(0)]))
            emitEvent(kind: "network", payload: .object(["online": .bool(isOnline)]))
        }
    }

    var nativeIntakeToken: NativeIntakeSurfaceToken {
        NativeIntakeSurfaceToken(
            surface: isDemoContext ? .demo : .normalizedZoneB(pairingId),
            generation: nativeIntakeState.generation
        )
    }

    func recordUserActivation() {
        gate.recordUserActivation(at: ProcessInfo.processInfo.systemUptime)
    }

    func nativeIntakeTarget() -> NativeIntakeTarget? {
        guard nativeIntakeState.isReady,
              !isBootCancelled,
              !isOfflineBootActive,
              let webView,
              let currentURL = webView.url,
              serverURL.allowsImpHost(for: currentURL) else {
            return nil
        }
        let paired = serverURL
        return NativeIntakeTarget(
            token: nativeIntakeToken,
            webView: webView,
            isURLAllowed: { url in
                guard let url else { return false }
                return paired.allowsImpHost(for: url)
            }
        )
    }

    @discardableResult
    func markNativeIntakeReady(forGeneration generation: UInt64) -> Bool {
        nativeIntakeState.markReady(forGeneration: generation)
    }

    func updateInstanceMetadata(
        instanceId: String,
        workspaceLabel: String,
        capabilities: [String],
        serverVersion: String?
    ) {
        self.instanceId = instanceId
        self.workspaceLabel = workspaceLabel
        self.gate.capabilities = capabilities
        self.serverVersion = serverVersion
    }

    func onlineReloadURL(fallback: URL) -> URL {
        if !loadedFromCachedShell,
           let current = webView?.url,
           serverURL.allowsImpHost(for: current),
           serverURL.relativePath(for: current) != "/shell.html" {
            return current
        }
        return fallback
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
        route: InstanceRoute?,
        reuseIfWarm: Bool,
        cachePolicy: URLRequest.CachePolicy = .useProtocolCachePolicy,
        uiVersion: String? = nil
    ) {
        cancelWatchdog()
        let normalizedVersion = uiVersion.flatMap { $0.isEmpty ? nil : $0 }
        if reuseIfWarm, isWarmOnline {
            if loadedUIVersion == nil {
                loadedUIVersion = normalizedVersion
            }
            isOptimisticBootActive = false
            isBootCancelled = false
            bootGeneration = nil
            completedOfflineOutcome = nil
            setLoadingMask(visible: false)
            if let route {
                emitEvent(kind: "deepLink", payload: route.toJSONValue())
            }
            if isPaused {
                emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(0)]))
                emitEvent(kind: "network", payload: .object(["online": .bool(true)]))
            }
            return
        }
        cancelPendingOfflineContinuation()
        isOfflineBootActive = false
        isOptimisticBootActive = false
        isBootCancelled = false
        hasCompletedOnlineLoad = false
        loadedUIVersion = normalizedVersion
        nativeIntakeState.beginOnlineLoad()
        loadedFromCachedShell = false
        isPaused = false
        bootGeneration = nil
        scriptBootGeneration = nil
        completedOfflineOutcome = nil
        gate.activationGate.reset()
        installBootstrapScript(
            enableOfflineBootGuard: false,
            bootGeneration: nil,
            initialConstraints: owner?.currentEnvironment().hostConstraints
        )
        setLoadingMask(visible: false)

        var request = URLRequest(url: entryURL, cachePolicy: cachePolicy)
        for (name, value) in PairingCredentials.sanitizeProxyHeaders(proxyHeaders) {
            request.setValue(value, forHTTPHeaderField: name)
        }
        webView?.load(request)
    }

    #if DEBUG
    func reloadFromOriginOrLoad(_ entryURL: URL) {
        guard let wv = webView else { return }
        hasCompletedOnlineLoad = false
        nativeIntakeState.beginOnlineLoad()
        if let currentURL = wv.url, serverURL.contains(currentURL) {
            wv.reloadFromOrigin()
        } else {
            wv.load(URLRequest(url: entryURL, cachePolicy: .reloadIgnoringLocalCacheData))
        }
    }
    #endif

    func loadOffline(
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        generation: UInt64?,
        uiVersion: String? = nil
    ) async -> OfflineOpenOutcome {
        beginOfflineLoad(
            shellURL: shellURL,
            timeoutSeconds: timeoutSeconds,
            generation: generation,
            optimistic: false,
            uiVersion: uiVersion
        )
        return await awaitOfflineLoad(generation: generation)
    }

    func beginOfflineLoad(
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        generation: UInt64?,
        optimistic: Bool,
        uiVersion: String? = nil
    ) {
        cancelPendingOfflineContinuation()
        completedOfflineOutcome = nil
        isOptimisticBootActive = optimistic
        startOfflineRequest(
            shellURL: shellURL,
            timeoutSeconds: timeoutSeconds,
            generation: generation,
            uiVersion: uiVersion
        )
    }

    func awaitOfflineLoad(generation: UInt64?) async -> OfflineOpenOutcome {
        if let generation, bootGeneration != generation {
            return .cancelled
        }
        if isBootCancelled {
            return .cancelled
        }
        if let generation,
           let done = completedOfflineOutcome,
           done.generation == generation,
           !isOfflineBootActive {
            return done.outcome
        }
        if !isOfflineBootActive {
            return webView != nil ? .opened : .cancelled
        }
        cancelPendingOfflineContinuation()
        return await withCheckedContinuation { continuation in
            self.pendingOfflineOpen = continuation
        }
    }

    func reuseWarmForOptimistic(generation: UInt64) {
        cancelWatchdog()
        cancelPendingOfflineContinuation()
        bootGeneration = generation
        isBootCancelled = false
        isOptimisticBootActive = true
        isOfflineBootActive = false
        completedOfflineOutcome = (generation, .opened)
        setLoadingMask(visible: false)
    }

    func promoteToOnline(
        generation: UInt64,
        bufferedRoutes: [InstanceRoute],
        uiVersion: String? = nil
    ) -> Bool {
        guard webView != nil,
              !isBootCancelled,
              !isOfflineBootActive,
              bootGeneration == generation else {
            return false
        }
        cancelWatchdog()
        isOptimisticBootActive = false
        hasCompletedOnlineLoad = true
        if let uiVersion, !uiVersion.isEmpty {
            loadedUIVersion = uiVersion
        }
        setLoadingMask(visible: false)
        // Disarm the offline guard in the live document and for any future in-page reload while
        // preserving the live document's eventChannel/eventToken (zero reload).
        installBootstrapScript(
            enableOfflineBootGuard: false,
            bootGeneration: scriptBootGeneration,
            rotateEventChannel: false,
            initialConstraints: owner?.currentEnvironment().hostConstraints
        )
        emitEvent(kind: "disarmOfflineGuard", payload: nil)
        emitEvent(kind: "constraints", payload: latestConstraints.toJSONValue())
        for route in bufferedRoutes {
            emitEvent(kind: "deepLink", payload: route.toJSONValue())
        }
        // Notify Zone B to reopen SSE, drain the outbox, and schedule any background shell rewarm
        // strictly after the caller has injected the minted session cookie.
        if isPaused {
            emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(0)]))
        }
        emitEvent(kind: "network", payload: .object(["online": .bool(true)]))
        _ = resolveOfflineOpen(.opened)
        return true
    }

    func settleOptimisticOffline(generation: UInt64) {
        guard bootGeneration == generation, !isBootCancelled else { return }
        isOptimisticBootActive = false
        if !isOfflineBootActive {
            setLoadingMask(visible: false)
            if isPaused {
                emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(0)]))
            }
        }
    }

    func cancelOptimisticBoot(generation: UInt64) {
        guard bootGeneration == generation else { return }
        isOptimisticBootActive = false
        isBootCancelled = true
        warmer.cancel()
        if isOfflineBootActive {
            cancelWatchdog()
            isOfflineBootActive = false
            nativeIntakeState.invalidate()
            webView?.stopLoading()
            setLoadingMask(visible: false)
        }
        completedOfflineOutcome = (generation, .cancelled)
        cancelPendingOfflineContinuation()
    }

    func resolveShellStateGeneration(reported: UInt64?) -> (accepted: Bool, generation: UInt64?) {
        guard webView != nil, !isBootCancelled else { return (false, nil) }
        if let reported {
            guard reported == scriptBootGeneration else { return (false, nil) }
            return (true, bootGeneration)
        }
        if scriptBootGeneration != nil {
            return (false, nil)
        }
        return (true, bootGeneration)
    }

    private func startOfflineRequest(
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        generation: UInt64?,
        uiVersion: String? = nil
    ) {
        cancelWatchdog()
        isOfflineBootActive = true
        isBootCancelled = false
        hasCompletedOnlineLoad = false
        loadedUIVersion = uiVersion.flatMap { $0.isEmpty ? nil : $0 }
        nativeIntakeState.beginCachedShellBoot()
        loadedFromCachedShell = true
        isPaused = false
        bootGeneration = generation
        scriptBootGeneration = generation
        gate.activationGate.reset()
        installBootstrapScript(
            enableOfflineBootGuard: true,
            bootGeneration: generation,
            initialConstraints: owner?.currentEnvironment().hostConstraints
        )
        setLoadingMask(visible: true)

        let request = URLRequest(
            url: shellURL,
            cachePolicy: .returnCacheDataDontLoad,
            timeoutInterval: timeoutSeconds
        )
        webView?.load(request)
        scheduleWatchdog(seconds: timeoutSeconds, isProvisional: true, generation: generation)
    }

    private func cancelPendingOfflineContinuation() {
        if let prior = pendingOfflineOpen {
            pendingOfflineOpen = nil
            prior.resume(returning: .cancelled)
        }
    }

    private func resolveOfflineOpen(_ outcome: OfflineOpenOutcome) -> Bool {
        if let gen = bootGeneration {
            completedOfflineOutcome = (gen, outcome)
        }
        if let pending = pendingOfflineOpen {
            pendingOfflineOpen = nil
            pending.resume(returning: outcome)
            return true
        }
        return false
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

    /// Viewport that page-relative `switcher.setFrame` coordinates refer to.
    fileprivate var switcherSourceView: UIView? { webView }

    func emitEvent(kind: String, payload: JSONValue?) {
        if kind == "pause" {
            isPaused = true
        } else if kind == "resume" {
            isPaused = false
        }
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

    func teardown() {
        cancelWatchdog()
        refreshTimerTask?.cancel()
        refreshTimerTask = nil
        warmer.cancel()
        isBootCancelled = true
        isOptimisticBootActive = false
        isOfflineBootActive = false
        hasCompletedOnlineLoad = false
        nativeIntakeState.invalidate()
        completedOfflineOutcome = nil
        cancelPendingOfflineContinuation()
        if let wv = webView {
            WebViewShell.teardown(
                wv,
                handlerNames: [
                    ImpromptuConstants.impHostHandlerName,
                    ImpromptuConstants.nativeIntakeHandlerName,
                ],
                scrollPinner: scrollPinner,
                downloadCoordinator: owner?.downloadCoordinator
            )
            webView = nil
        }
        containerView.removeFromSuperview()
    }

    func resetKeyboardScrollOffsetIfUnzoomed() {
        webView?.resetKeyboardScrollOffsetIfUnzoomed()
    }

    var canGoBack: Bool {
        webView?.canGoBack == true
    }

    @discardableResult
    func goBack() -> Bool {
        guard let webView, webView.canGoBack else { return false }
        webView.goBack()
        return true
    }

    func updateConstraints(_ constraints: HostConstraints) {
        if constraints != latestConstraints {
            installBootstrapScript(
                enableOfflineBootGuard: scriptOfflineGuardEnabled,
                bootGeneration: scriptBootGeneration,
                rotateEventChannel: false,
                initialConstraints: constraints
            )
        }
        emitEvent(kind: "constraints", payload: constraints.toJSONValue())
    }

    func applyStatusBarAppearance(_ appearance: StatusBarAppearance) {
        statusBarAppearance = appearance
        let surface = appearance.rgb?.uiColor ?? (UIColor(named: "LaunchBackground") ?? .systemBackground)
        containerView.backgroundColor = surface
        loadingMask.backgroundColor = surface
        if let webView {
            WebViewShell.applySurfaceColor(surface, to: webView)
        }
    }

    private func installBootstrapScript(
        enableOfflineBootGuard: Bool,
        bootGeneration: UInt64? = nil,
        rotateEventChannel: Bool = true,
        initialConstraints: HostConstraints? = nil
    ) {
        if let initialConstraints {
            latestConstraints = initialConstraints
        }
        scriptOfflineGuardEnabled = enableOfflineBootGuard
        guard let ucc = webView?.configuration.userContentController else { return }
        if rotateEventChannel {
            eventChannel = "__imp_host_ev_\(UUID().uuidString.replacingOccurrences(of: "-", with: ""))"
            eventToken = UUID().uuidString.replacingOccurrences(of: "-", with: "")
        }
        ucc.removeAllUserScripts()
        let source = ImpHostScripts.makeBootstrapScript(
            pairedServer: serverURL,
            eventChannel: eventChannel,
            eventToken: eventToken,
            enableOfflineBootGuard: enableOfflineBootGuard,
            bootGeneration: bootGeneration,
            capabilities: gate.capabilities,
            isDemoContext: isDemoContext,
            initialConstraints: latestConstraints
        )
        let script = WKUserScript(
            source: source,
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        )
        ucc.addUserScript(script)
        let intakeScript = WKUserScript(
            source: NativeIntakeScripts.makeBootstrapScript(for: serverURL),
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        )
        ucc.addUserScript(intakeScript)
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

    private func scheduleWatchdog(seconds: TimeInterval, isProvisional: Bool, generation: UInt64?) {
        cancelWatchdog()
        watchdogTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(max(0.1, seconds) * 1_000_000_000))
            guard !Task.isCancelled, let self else { return }
            await self.owner?.handleBootEvent(for: self, generation: generation) { machine in
                isProvisional
                    ? machine.provisionalWatchdogFired(generation: generation)
                    : machine.readyWatchdogFired(generation: generation)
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

    func applyTransition(_ transition: OfflineBootTransition, registry: InstanceRegistry) -> Bool {
        switch transition {
        case .none, .markNeedsRewarm, .clearOfflineShellOnly:
            return false
        case let .startReadyWatchdog(timeoutSeconds):
            scheduleWatchdog(seconds: timeoutSeconds, isProvisional: false, generation: bootGeneration)
            return false
        case let .revealReady(bufferedRoutes):
            cancelWatchdog()
            isOfflineBootActive = false
            nativeIntakeState.markCachedShellRevealed()
            setLoadingMask(visible: false)
            emitEvent(kind: "disarmOfflineGuard", payload: nil)
            for route in bufferedRoutes {
                emitEvent(kind: "deepLink", payload: route.toJSONValue())
            }
            _ = resolveOfflineOpen(.opened)
            return false
        case let .reloadCachedOnce(url, _, timeoutSeconds):
            completedOfflineOutcome = nil
            startOfflineRequest(
                shellURL: url,
                timeoutSeconds: timeoutSeconds,
                generation: bootGeneration
            )
            return false
        case let .fallbackAndClearShell(reason):
            cancelWatchdog()
            isOfflineBootActive = false
            loadedFromCachedShell = false
            nativeIntakeState.invalidate()
            webView?.stopLoading()
            if !isOptimisticBootActive {
                setLoadingMask(visible: false)
            }
            let resumed = resolveOfflineOpen(.fallback(reason: reason, registry: registry))
            // Caller of instance.open handles fallback once the open (or parallel probe) settles.
            return resumed || isOptimisticBootActive
        }
    }

    // MARK: - WKScriptMessageHandlerWithReply (imp-host-v1)

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        if message.name == ImpromptuConstants.nativeIntakeHandlerName {
            guard let intake = owner?.nativeIntakeController else {
                replyHandler(nil, BridgeError.encodeReplyError(code: "unauthorized_frame", message: "Bridge unavailable."))
                return
            }
            let frame = message.frameInfo.makeFrameContext(webViewURL: webView?.url)
            let token = nativeIntakeToken
            intake.handleMessage(
                body: message.body,
                frame: frame,
                token: token,
                pairedServer: serverURL,
                onReady: { [weak self] in
                    guard let self, !self.isOfflineBootActive, !self.isBootCancelled else { return }
                    self.nativeIntakeState.markReady(forGeneration: token.generation)
                },
                replyHandler: replyHandler
            )
            return
        }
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

        let receivedBootGeneration = bootGeneration
        Task { @MainActor [weak self, weak owner] in
            guard let self, let owner else {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: "Instance closed."))
                return
            }
            do {
                let reply = try await owner.dispatchImpHost(
                    request,
                    from: self,
                    receivedBootGeneration: receivedBootGeneration
                )
                try reply.validate(maxBytes: request.maxReplyBytes, rejectTier1Keys: true)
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
        if navigationAction.shouldPerformDownload {
            let sourceCtx = navigationAction.sourceFrame.makeFrameContext(webViewURL: webView.url)
            if owner?.downloadCoordinator != nil,
               WebDownloadPolicy.allowsZoneBDownload(
                   url: url,
                   sourceFrame: sourceCtx,
                   pairedServer: serverURL
               ) {
                decisionHandler(.download)
            } else {
                decisionHandler(.cancel)
            }
            return
        }
        // target="_blank" or main-frame navigation leaving (pairedOrigin, base_path) -> openExternal.
        if navigationAction.targetFrame == nil {
            decisionHandler(.cancel)
            routeExternalIfAllowed(url, navigationType: navigationAction.navigationType, isNewWindow: true)
            return
        }
        guard navigationAction.targetFrame?.isMainFrame == true else {
            // Subframes (/widget_frame, /imp-frame.html, /frame/*, /api/frame/{cap}, about:blank) never receive ImpHost.
            decisionHandler(.allow)
            return
        }
        if FrameGuard.allowsZoneBMainFrameNavigation(to: url, pairedServer: serverURL) {
            decisionHandler(.allow)
            return
        }
        decisionHandler(.cancel)
        if isOfflineBootActive {
            let gen = bootGeneration
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self, generation: gen) {
                    $0.didFailProvisionalNavigation(generation: gen)
                }
            }
            return
        }
        routeExternalIfAllowed(url, navigationType: navigationAction.navigationType, isNewWindow: false)
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void
    ) {
        let policy = WebViewShell.responsePolicy(for: navigationResponse) { url in
            owner?.downloadCoordinator != nil
                && WebDownloadPolicy.allowsZoneBDownloadURL(url, pairedServer: serverURL)
        }
        decisionHandler(policy)
    }

    func webView(
        _ webView: WKWebView,
        navigationAction: WKNavigationAction,
        didBecome download: WKDownload
    ) {
        owner?.downloadCoordinator?.attach(download, from: webView, scope: .zoneB(serverURL))
    }

    func webView(
        _ webView: WKWebView,
        navigationResponse: WKNavigationResponse,
        didBecome download: WKDownload
    ) {
        owner?.downloadCoordinator?.attach(download, from: webView, scope: .zoneB(serverURL))
    }

    private func routeExternalIfAllowed(
        _ url: URL,
        navigationType: WKNavigationType,
        isNewWindow: Bool
    ) {
        guard let safeURL = NormalizedServerURL.validateExternalURL(url.absoluteString) else {
            return
        }
        let now = ProcessInfo.processInfo.systemUptime
        let activated = ExternalLinkActivationPolicy.isAllowed(
            consumedGesture: gate.activationGate.consume(at: now),
            isVoiceOverRunning: UIAccessibility.isVoiceOverRunning,
            isLinkActivated: navigationType == .linkActivated,
            isNewWindow: isNewWindow
        )
        guard activated else { return }
        Task { @MainActor [weak owner] in
            guard let owner else { return }
            _ = await owner.delegate?.instanceViewManager(owner, openExternal: safeURL)
        }
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        owner?.notePageLost(for: self)
        if let owner {
            let constraints = owner.currentEnvironment().hostConstraints
            updateConstraints(constraints)
            resetKeyboardScrollOffsetIfUnzoomed()
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        if let owner {
            let constraints = owner.currentEnvironment().hostConstraints
            updateConstraints(constraints)
            resetKeyboardScrollOffsetIfUnzoomed()
        }
        if isOfflineBootActive {
            let gen = bootGeneration
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self, generation: gen) {
                    $0.didFinishNavigation(generation: gen)
                }
            }
        } else if !loadedFromCachedShell, let url = webView.url, serverURL.allowsImpHost(for: url) {
            hasCompletedOnlineLoad = true
            let intakeGen = nativeIntakeState.generation
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleOnlineLoadFinished(for: self, intakeGeneration: intakeGen)
            }
        }
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        let nsErr = error as NSError
        if nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorCancelled {
            return
        }
        if isOfflineBootActive {
            let gen = bootGeneration
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self, generation: gen) {
                    $0.didFailProvisionalNavigation(generation: gen)
                }
            }
        } else if !isBootCancelled {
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
            let gen = bootGeneration
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.owner?.handleBootEvent(for: self, generation: gen) {
                    $0.didFailNavigation(generation: gen)
                }
            }
        }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        owner?.notePageLost(for: self)
        nativeIntakeState.invalidate()
        let gen = bootGeneration
        let wasOnline = hasCompletedOnlineLoad
        let wasCachedShell = loadedFromCachedShell
        let wasOptimistic = isOptimisticBootActive
        // Clear synchronously so `warmResumeMode` cannot resume a blank jetsammed WKWebView
        // before the async recovery task runs (or across `await`s).
        hasCompletedOnlineLoad = false
        loadedFromCachedShell = false
        Task { @MainActor [weak self] in
            guard let self, let owner = self.owner, self.webView === webView else { return }
            let online = owner.currentEnvironment().isSatisfied
            if wasOnline && !wasOptimistic {
                if online {
                    if wasCachedShell {
                        await owner.reloadSlotOnline(self)
                    } else {
                        self.nativeIntakeState.beginOnlineLoad()
                        webView.reload()
                    }
                } else {
                    await owner.handleOnlineLoadFailed(for: self, tlsFailed: false)
                }
                return
            }
            // Unpromoted cached-shell slots (including optimistic boots or transient-5xx offline
            // sessions while NWPath is satisfied) recover via the single cached reload before fallback.
            await owner.handleBootEvent(for: self, generation: gen) {
                $0.webContentProcessDidTerminate(isOnline: false, generation: gen)
            }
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
            routeExternalIfAllowed(url, navigationType: navigationAction.navigationType, isNewWindow: true)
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
    let liveActivityManager: LiveActivityManager
    let backgroundEngine: BackgroundEngineController?
    let nativeIntakeController: NativeIntakeController?
    let downloadCoordinator: WebViewDownloadCoordinator?
    weak var delegate: InstanceViewManagerDelegate?

    private var lru: LRUTracker<String>
    private var slots: [String: InstanceWebViewSlot] = [:]
    #if DEBUG
    private var debugLiveSlot: InstanceWebViewSlot?

    var debugLiveServerURL: NormalizedServerURL? {
        debugLiveSlot?.serverURL
    }

    var debugLiveStatusBarAppearance: StatusBarAppearance? {
        debugLiveSlot?.statusBarAppearance
    }
    #endif
    private(set) var activePairingId: String? {
        didSet {
            backgroundEngine?.setActiveForegroundPairingId(activePairingId)
        }
    }
    private var lastForegroundInstanceId: String?

    var hasActiveEphemeralHost: Bool {
        #if DEBUG
        return debugLiveSlot != nil
        #else
        return false
        #endif
    }

    var activeInstanceId: String? {
        guard let activePairingId else { return nil }
        return slots[activePairingId]?.instanceId
    }

    var activeServerVersion: String? {
        guard !hasActiveEphemeralHost, let activePairingId else { return nil }
        return slots[activePairingId]?.serverVersion
    }

    func activeNativeIntakeTarget() -> NativeIntakeTarget? {
        #if DEBUG
        if let debugLiveSlot {
            return debugLiveSlot.nativeIntakeTarget()
        }
        #endif
        guard let activePairingId, let slot = slots[activePairingId] else { return nil }
        return slot.nativeIntakeTarget()
    }

    func recordActiveUserActivation() {
        #if DEBUG
        if let debugLiveSlot {
            debugLiveSlot.recordUserActivation()
            return
        }
        #endif
        guard let activePairingId, let slot = slots[activePairingId] else { return }
        slot.recordUserActivation()
    }

    init(
        coordinator: PairingCoordinator,
        hostContainer: UIView,
        liveActivityManager: LiveActivityManager? = nil,
        backgroundEngine: BackgroundEngineController? = nil,
        nativeIntakeController: NativeIntakeController? = nil,
        downloadCoordinator: WebViewDownloadCoordinator? = nil,
        lruCapacity: Int = ImpromptuConstants.maxInstanceViewLRUCapacity
    ) {
        self.coordinator = coordinator
        self.hostContainer = hostContainer
        self.liveActivityManager = liveActivityManager ?? .shared
        self.backgroundEngine = backgroundEngine
        self.nativeIntakeController = nativeIntakeController
        self.downloadCoordinator = downloadCoordinator
        self.lru = LRUTracker(capacity: lruCapacity)
    }

    func emitStagedDelta(_ delta: StagedDeltaRecord, forPairingId pairingId: String) {
        guard let slot = slots[pairingId.lowercased()],
              slot.instanceId == delta.instanceId else {
            return
        }
        let maxDepth = max(1, ImpromptuConstants.maxEnvelopeDepth - 2)
        let primaryCap = delta.hasStagedSync
            ? (ImpromptuConstants.maxStagedDeltaReplyBytes - 1_024)
            : (ImpromptuConstants.maxPushDeltaBytes + 1_024)
        var payload = delta.toJSONValue()
        if (try? payload.validate(maxBytes: primaryCap, maxDepth: maxDepth, rejectTier1Keys: true)) == nil {
            guard delta.hasStagedSync else { return }
            let stripped = delta.withoutStagedSync().toJSONValue()
            guard (try? stripped.validate(
                maxBytes: ImpromptuConstants.maxPushDeltaBytes + 1_024,
                maxDepth: maxDepth,
                rejectTier1Keys: true
            )) != nil else {
                return
            }
            payload = stripped
        }
        slot.emitEvent(kind: "stagedDelta", payload: payload)
    }

    func emitOutboxReceipts(_ receipts: [BackgroundOutboxReceipt], forPairingId pairingId: String) {
        guard !receipts.isEmpty, let slot = slots[pairingId.lowercased()] else { return }
        let chunks = BackgroundOutboxEngine.chunkReceipts(
            receipts,
            maxBytes: ImpromptuConstants.maxEnvelopeBytes,
            wrapperOverheadBytes: 16
        )
        for chunk in chunks {
            let payload = JSONValue.array(chunk.map { $0.toJSONValue() })
            guard (try? payload.validate(
                maxBytes: ImpromptuConstants.maxEnvelopeBytes,
                rejectTier1Keys: true
            )) != nil else {
                continue
            }
            slot.emitEvent(kind: "outboxReceipts", payload: payload)
        }
    }

    static func workspaceLabel(for instance: SavedInstance) -> String {
        for candidate in [instance.alias, instance.displayName] {
            if let trimmed = candidate?.trimmingCharacters(in: .whitespacesAndNewlines),
               !trimmed.isEmpty {
                return trimmed
            }
        }
        return ImpromptuLiveActivityLimits.defaultWorkspaceLabel
    }

    func refreshInstanceMetadata(from registry: InstanceRegistry) {
        let caps = liveActivityManager.capabilities(extending: ImpromptuConstants.impHostCapabilities)
        for instance in registry.instances {
            let key = instance.pairingId.lowercased()
            slots[key]?.updateInstanceMetadata(
                instanceId: instance.instanceId,
                workspaceLabel: Self.workspaceLabel(for: instance),
                capabilities: caps,
                serverVersion: instance.handshake.serverVersion
            )
        }
    }

    func currentEnvironment() -> NetworkEnvironment {
        delegate?.instanceViewManagerCurrentEnvironment(self) ?? NetworkEnvironment(isSatisfied: false)
    }

    static func onlineLoadPolicy(
        forceReload: Bool,
        needsRewarm: Bool = false,
        loadedUIVersion: String? = nil,
        targetUIVersion: String? = nil
    ) -> (reuseIfWarm: Bool, cachePolicy: URLRequest.CachePolicy) {
        let versionChanged: Bool
        if let loaded = loadedUIVersion, !loaded.isEmpty,
           let target = targetUIVersion, !target.isEmpty {
            versionChanged = loaded != target
        } else {
            versionChanged = false
        }
        return (forceReload || needsRewarm || versionChanged)
            ? (reuseIfWarm: false, cachePolicy: .reloadIgnoringLocalCacheData)
            : (reuseIfWarm: true, cachePolicy: .useProtocolCachePolicy)
    }

    /// Reloads an active Zone B slot after foreground resume or reconnect when the server's
    /// probed `ui_version` changed, or when a cached offline shell is marked `needsRewarm`.
    /// An already-online slot matching `targetUIVersion` is kept warm so a pending offline
    /// re-warm (e.g. deferred on Low Data Mode) cannot trigger a reload loop.
    static func shouldReloadOnReconnect(
        loadedUIVersion: String?,
        targetUIVersion: String?,
        loadedFromCachedShell: Bool,
        needsRewarm: Bool
    ) -> Bool {
        !onlineLoadPolicy(
            forceReload: false,
            needsRewarm: loadedFromCachedShell && needsRewarm,
            loadedUIVersion: loadedUIVersion,
            targetUIVersion: targetUIVersion
        ).reuseIfWarm
    }

    func openOnline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        entryURL: URL,
        session: SessionMintResult?,
        route: InstanceRoute?,
        forceReload: Bool = false,
        isCurrent: @MainActor () -> Bool = { true }
    ) async {
        guard isCurrent(), let uuid = instance.pairingUUID else { return }
        let slot = acquireSlot(instance: instance, uuid: uuid, serverURL: serverURL)
        if let session {
            await slot.injectSessionCookie(session)
            guard isCurrent(), slots[slot.pairingId] === slot else { return }
        }
        let proxy = await coordinator.proxyHeaders(forPairingId: instance.pairingId, serverURL: serverURL)
        guard isCurrent(), slots[slot.pairingId] === slot else { return }
        activateSlot(slot)
        let resolvedEntryURL: URL
        if let route,
           route.view == LiveActivityView.needsYou.rawValue,
           let routed = LiveActivityDeepLinkRouter.workbenchEntryURL(for: serverURL, route: route) {
            resolvedEntryURL = routed
        } else {
            resolvedEntryURL = entryURL
        }
        let targetUIVersion = instance.handshake.uiVersion
        let policy = Self.onlineLoadPolicy(
            forceReload: forceReload,
            needsRewarm: instance.offlineShell?.needsRewarm == true,
            loadedUIVersion: slot.loadedUIVersion,
            targetUIVersion: targetUIVersion
        )
        slot.loadOnline(
            entryURL: resolvedEntryURL,
            proxyHeaders: proxy,
            route: route,
            reuseIfWarm: policy.reuseIfWarm,
            cachePolicy: policy.cachePolicy,
            uiVersion: targetUIVersion
        )
    }

    func openOffline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        generation: UInt64?,
        registry: InstanceRegistry
    ) async -> OfflineOpenOutcome {
        guard let uuid = instance.pairingUUID else {
            return .fallback(reason: .instanceNotFound, registry: registry)
        }
        let slot = acquireSlot(instance: instance, uuid: uuid, serverURL: serverURL)
        activateSlot(slot)
        let outcome = await slot.loadOffline(
            shellURL: shellURL,
            timeoutSeconds: timeoutSeconds,
            generation: generation,
            uiVersion: instance.offlineShell?.warmedUIVersion
        )
        if case .fallback = outcome, activePairingId == slot.pairingId {
            deactivateActiveSlot()
        }
        return outcome
    }

    /// Mounts a warmed Zone B shell immediately (or reuses a warm in-memory LRU slot) while
    /// `PairingCoordinator.completeOptimisticOpen` runs `probeServer` + `ensureSession` in parallel.
    func beginOptimisticOpen(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        generation: UInt64
    ) async -> Bool {
        guard let uuid = instance.pairingUUID else { return false }
        let slot = acquireSlot(instance: instance, uuid: uuid, serverURL: serverURL)
        activateSlot(slot)
        if slot.isWarmOnline {
            slot.reuseWarmForOptimistic(generation: generation)
            if let routes = await coordinator.markOptimisticWarmSlotReady(
                pairingId: instance.pairingId,
                generation: generation
            ),
               slots[slot.pairingId] === slot,
               slot.bootGeneration == generation,
               !slot.isBootCancelled {
                for route in routes {
                    slot.emitEvent(kind: "deepLink", payload: route.toJSONValue())
                }
            }
            return true
        }
        slot.beginOfflineLoad(
            shellURL: shellURL,
            timeoutSeconds: timeoutSeconds,
            generation: generation,
            optimistic: true,
            uiVersion: instance.offlineShell?.warmedUIVersion
        )
        return true
    }

    func awaitOfflineOpen(pairingId: String, generation: UInt64) async -> OfflineOpenOutcome {
        guard let slot = slots[pairingId.lowercased()] else { return .cancelled }
        return await slot.awaitOfflineLoad(generation: generation)
    }

    func injectSessionCookie(
        _ session: SessionMintResult,
        pairingId: String,
        generation: UInt64
    ) async -> Bool {
        let key = pairingId.lowercased()
        guard let slot = slots[key],
              slot.bootGeneration == generation,
              !slot.isBootCancelled else {
            return false
        }
        await slot.injectSessionCookie(session)
        return slots[key] === slot && slot.bootGeneration == generation && !slot.isBootCancelled
    }

    func promoteOptimisticOpen(
        pairingId: String,
        generation: UInt64,
        bufferedRoutes: [InstanceRoute],
        uiVersion: String? = nil,
        serverVersion: String? = nil
    ) -> Bool {
        let key = pairingId.lowercased()
        guard activePairingId == key, let slot = slots[key] else { return false }
        let promoted = slot.promoteToOnline(
            generation: generation,
            bufferedRoutes: bufferedRoutes,
            uiVersion: uiVersion
        )
        if promoted {
            slot.serverVersion = serverVersion
        }
        return promoted
    }

    func settleOptimisticOffline(pairingId: String, generation: UInt64) {
        slots[pairingId.lowercased()]?.settleOptimisticOffline(generation: generation)
    }

    func cancelOptimisticBoot(pairingId: String, generation: UInt64) {
        slots[pairingId.lowercased()]?.cancelOptimisticBoot(generation: generation)
    }

    #if DEBUG
    /// Opens an unpaired live Impromptu host in an ephemeral `.nonPersistent()` Zone B slot
    /// (Debug builds only), reusing the unified `InstanceWebViewSlot` and `WebViewShell` plumbing
    /// without touching `PairingCoordinator`, Keychain, APNs, or persistent partitions.
    @discardableResult
    func openDebugLiveHost(_ serverURL: NormalizedServerURL) -> Bool {
        guard let entryURL = DebugLiveHostConfig.entryURL(for: serverURL) else {
            return false
        }
        deactivateActiveSlot(endLiveActivity: true)
        let uuid = UUID()
        let capabilities = liveActivityManager.capabilities(
            extending: ImpromptuConstants.impHostDemoCapabilities
        )
        let slot = InstanceWebViewSlot(
            pairingId: uuid.uuidString.lowercased(),
            pairingUUID: uuid,
            instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
            workspaceLabel: ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
            serverURL: serverURL,
            capabilities: capabilities,
            initialConstraints: currentEnvironment().hostConstraints,
            dataStore: .nonPersistent(),
            isDemoContext: true,
            owner: self
        )
        slot.containerView.translatesAutoresizingMaskIntoConstraints = false
        hostContainer.addSubview(slot.containerView)
        NSLayoutConstraint.activate([
            slot.containerView.topAnchor.constraint(equalTo: hostContainer.topAnchor),
            slot.containerView.leadingAnchor.constraint(equalTo: hostContainer.leadingAnchor),
            slot.containerView.trailingAnchor.constraint(equalTo: hostContainer.trailingAnchor),
            slot.containerView.bottomAnchor.constraint(equalTo: hostContainer.bottomAnchor),
        ])
        hostContainer.bringSubviewToFront(slot.containerView)
        debugLiveSlot = slot
        slot.loadOnline(
            entryURL: entryURL,
            proxyHeaders: [:],
            route: nil,
            reuseIfWarm: false,
            cachePolicy: .reloadIgnoringLocalCacheData
        )
        delegate?.instanceViewManager(self, didUpdateStatusBar: slot.statusBarAppearance)
        return true
    }

    func reloadDebugLiveHost() {
        guard let slot = debugLiveSlot,
              let entryURL = DebugLiveHostConfig.entryURL(for: slot.serverURL) else {
            return
        }
        slot.reloadFromOriginOrLoad(entryURL)
    }

    func closeDebugLiveHost() {
        guard let slot = debugLiveSlot else { return }
        debugLiveSlot = nil
        nativeIntakeController?.revokeSurface(.demo)
        slot.teardown()
        let manager = liveActivityManager
        Task { @MainActor in
            await manager.handleDemoExit()
        }
    }
    #endif

    func canResumeWarmSlot(pairingId: String) -> Bool {
        warmResumeMode(pairingId: pairingId) != nil
    }

    func warmResumeMode(pairingId: String) -> WarmResumeMode? {
        slots[pairingId.lowercased()]?.warmResumeMode
    }

    /// Tells the page that hosted the embedded Servers view that the native side closed it.
    func emitSwitcherDismissed(toPairingId pairingId: String) {
        slots[pairingId.lowercased()]?.emitEvent(kind: "switcherDismissed", payload: nil)
    }

    fileprivate func notePageLost(for slot: InstanceWebViewSlot) {
        guard slots[slot.pairingId] === slot else { return }
        delegate?.instanceViewManager(self, didLosePageFor: slot.pairingId)
    }

    /// Re-activates an already-loaded, paused Zone B slot without reloading its `WKWebView`.
    func resumeWarmSlot(pairingId: String) -> WarmResumeMode? {
        let key = pairingId.lowercased()
        guard let slot = slots[key], let mode = slot.warmResumeMode else {
            return nil
        }
        for evictedId in lru.touch(key) where evictedId != key {
            evictSlot(evictedId)
        }
        activateSlot(slot)
        slot.resumeWarm(isOnline: currentEnvironment().isSatisfied)
        return mode
    }

    func deactivateActiveSlot(endLiveActivity: Bool = false) {
        #if DEBUG
        closeDebugLiveHost()
        #endif
        var instanceToRelease: String?
        var releasedPairingId = ""
        if let id = activePairingId, let slot = slots[id] {
            slot.cancelInFlightWarm()
            slot.emitEvent(kind: "pause", payload: nil)
            slot.containerView.isHidden = true
            if endLiveActivity {
                instanceToRelease = slot.instanceId
                releasedPairingId = id
            }
        } else if endLiveActivity, let last = lastForegroundInstanceId {
            instanceToRelease = last
        }
        activePairingId = nil
        if endLiveActivity {
            lastForegroundInstanceId = nil
            if let instanceToRelease {
                endLiveActivityIfUnowned(
                    instanceId: instanceToRelease,
                    excludingPairingId: releasedPairingId
                )
            }
        }
    }

    func destroySlot(pairingId: String) {
        let key = pairingId.lowercased()
        nativeIntakeController?.revokeSurface(.normalizedZoneB(key))
        lru.remove(key)
        let wasActive = activePairingId == key
        if wasActive {
            activePairingId = nil
        }
        if let slot = slots.removeValue(forKey: key) {
            let disconnectedInstanceId = slot.instanceId
            slot.teardown()
            endLiveActivityIfUnowned(instanceId: disconnectedInstanceId, excludingPairingId: key)
        }
        if wasActive {
            delegate?.instanceViewManager(self, didDetachActiveSlot: key)
        }
    }

    func evictIdleSlots() {
        let evicted = lru.evictAllExcept(activePairingId)
        for id in evicted {
            evictSlot(id)
        }
    }

    func handleMemoryWarning() {
        evictIdleSlots()
        #if DEBUG
        if let debugLiveSlot {
            debugLiveSlot.cancelInFlightWarm()
            debugLiveSlot.emitEvent(kind: "memoryWarning", payload: nil)
        }
        #endif
        guard let id = activePairingId, let slot = slots[id] else { return }
        slot.cancelInFlightWarm()
        slot.emitEvent(kind: "memoryWarning", payload: nil)
    }

    func resetKeyboardScrollOffsetIfUnzoomed() {
        #if DEBUG
        debugLiveSlot?.resetKeyboardScrollOffsetIfUnzoomed()
        #endif
        guard let id = activePairingId, let slot = slots[id] else { return }
        slot.resetKeyboardScrollOffsetIfUnzoomed()
    }

    var canGoBackInActiveSlot: Bool {
        #if DEBUG
        if let debugLiveSlot { return debugLiveSlot.canGoBack }
        #endif
        guard let id = activePairingId, let slot = slots[id] else { return false }
        return slot.canGoBack
    }

    @discardableResult
    func goBackInActiveSlot() -> Bool {
        #if DEBUG
        if let debugLiveSlot { return debugLiveSlot.goBack() }
        #endif
        guard let id = activePairingId, let slot = slots[id] else { return false }
        return slot.goBack()
    }

    func updateConstraints(_ constraints: HostConstraints) {
        #if DEBUG
        debugLiveSlot?.updateConstraints(constraints)
        #endif
        for slot in slots.values {
            slot.updateConstraints(constraints)
        }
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
        guard let id = activePairingId, let slot = slots[id], !slot.isOptimisticBootActive else { return }
        let env = currentEnvironment()
        slot.updateConstraints(env.hostConstraints)
        do {
            let outcome = try await coordinator.handleReconnectOrResume(pairingId: id, environment: env)
            switch outcome {
            case let .stayOnline(session, registry):
                if slots[id] === slot, let updated = registry.instance(forPairingId: id) {
                    slot.serverVersion = updated.handshake.serverVersion
                }
                delegate?.instanceViewManager(self, didUpdateRegistry: registry)
                guard slots[id] === slot else { return }
                if let session {
                    await slot.injectSessionCookie(session)
                }
                guard activePairingId == id, slots[id] === slot else { return }
                if await reloadActiveSlotIfStaleAfterReconnect(pairingId: id, slot: slot, registry: registry) {
                    return
                }
                slot.emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(max(0, hiddenMs))]))
                // Also signal online so Zone B reopens SSE even if WKWebView's navigator.onLine
                // lags transiently right after waking from iOS suspend.
                slot.emitEvent(kind: "network", payload: .object(["online": .bool(true)]))
            case .stayOffline:
                guard activePairingId == id, slots[id] === slot else { return }
                slot.emitEvent(kind: "resume", payload: .object(["hiddenMs": .int(max(0, hiddenMs))]))
            case let .fallback(reason, registry, revoked):
                if activePairingId == id {
                    deactivateActiveSlot()
                }
                if revoked || Self.shouldEndLiveActivity(for: reason) {
                    endLiveActivityIfUnowned(instanceId: slot.instanceId, excludingPairingId: id)
                }
                delegate?.instanceViewManager(self, didFallback: id, reason: reason, registry: registry, revoked: revoked)
            }
        } catch {
            // Preserve cached UI on transient errors.
            guard activePairingId == id, slots[id] === slot else { return }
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
        guard !slot.isOptimisticBootActive else { return }
        do {
            let outcome = try await coordinator.handleReconnectOrResume(pairingId: id, environment: currentEnvironment())
            switch outcome {
            case let .stayOnline(session, registry):
                if slots[id] === slot, let updated = registry.instance(forPairingId: id) {
                    slot.serverVersion = updated.handshake.serverVersion
                }
                delegate?.instanceViewManager(self, didUpdateRegistry: registry)
                guard slots[id] === slot else { return }
                if let session {
                    await slot.injectSessionCookie(session)
                }
                guard activePairingId == id, slots[id] === slot else { return }
                if await reloadActiveSlotIfStaleAfterReconnect(pairingId: id, slot: slot, registry: registry) {
                    return
                }
                slot.emitEvent(kind: "network", payload: .object(["online": .bool(true)]))
            case .stayOffline:
                break
            case let .fallback(reason, registry, revoked):
                if activePairingId == id {
                    deactivateActiveSlot()
                }
                if revoked || Self.shouldEndLiveActivity(for: reason) {
                    endLiveActivityIfUnowned(instanceId: slot.instanceId, excludingPairingId: id)
                }
                delegate?.instanceViewManager(self, didFallback: id, reason: reason, registry: registry, revoked: revoked)
            }
        } catch {
            // Preserve cached UI on transient errors.
        }
    }

    /// Reloads the active Zone B slot from origin when a reconnect/resume probe discovered a newer
    /// server `ui_version` (or a stale cached offline shell), returning `true` when the slot was
    /// reloaded or superseded while awaiting proxy headers.
    private func reloadActiveSlotIfStaleAfterReconnect(
        pairingId: String,
        slot: InstanceWebViewSlot,
        registry: InstanceRegistry
    ) async -> Bool {
        guard let updated = registry.instance(forPairingId: pairingId),
              let fallbackURL = slot.serverURL.onlineEntryURL(route: nil) else {
            return false
        }
        let targetUIVersion = updated.handshake.uiVersion
        let needsRewarm = updated.offlineShell?.needsRewarm == true
        guard Self.shouldReloadOnReconnect(
            loadedUIVersion: slot.loadedUIVersion,
            targetUIVersion: targetUIVersion,
            loadedFromCachedShell: slot.loadedFromCachedShell,
            needsRewarm: needsRewarm
        ) else {
            return false
        }
        let proxy = await coordinator.proxyHeaders(forPairingId: pairingId, serverURL: slot.serverURL)
        guard activePairingId == pairingId,
              slots[pairingId] === slot,
              Self.shouldReloadOnReconnect(
                  loadedUIVersion: slot.loadedUIVersion,
                  targetUIVersion: targetUIVersion,
                  loadedFromCachedShell: slot.loadedFromCachedShell,
                  needsRewarm: needsRewarm
              ) else {
            return true
        }
        let reloadURL = slot.onlineReloadURL(fallback: fallbackURL)
        slot.loadOnline(
            entryURL: reloadURL,
            proxyHeaders: proxy,
            route: nil,
            reuseIfWarm: false,
            cachePolicy: .reloadIgnoringLocalCacheData,
            uiVersion: targetUIVersion
        )
        return true
    }

    // MARK: - Slot Callbacks

    fileprivate func handleBootEvent(
        for slot: InstanceWebViewSlot,
        generation: UInt64? = nil,
        _ mutate: @escaping @Sendable (inout OfflineBootStateMachine) -> OfflineBootTransition
    ) async {
        guard slots[slot.pairingId] === slot, !slot.isBootCancelled else { return }
        if let generation, slot.bootGeneration != generation { return }
        guard let (transition, updatedRegistry) = try? await coordinator.applyBootEvent(
            pairingId: slot.pairingId,
            generation: generation,
            mutate
        ) else {
            return
        }
        guard slots[slot.pairingId] === slot, !slot.isBootCancelled else { return }
        if let generation, slot.bootGeneration != generation { return }
        let registry: InstanceRegistry
        if let updatedRegistry {
            registry = updatedRegistry
        } else if case .fallbackAndClearShell = transition {
            registry = (try? await coordinator.currentRegistry()) ?? .empty
            guard slots[slot.pairingId] === slot, !slot.isBootCancelled else { return }
            if let generation, slot.bootGeneration != generation { return }
        } else {
            registry = .empty
        }
        let handledByPendingOpen = slot.applyTransition(transition, registry: registry)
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
        case .revealReady:
            if activePairingId == slot.pairingId {
                nativeIntakeController?.scheduleFlush()
            }
        case .none, .startReadyWatchdog, .reloadCachedOnce:
            break
        }
    }

    fileprivate func reloadSlotOnline(_ slot: InstanceWebViewSlot) async {
        guard slots[slot.pairingId] === slot,
              let entryURL = slot.serverURL.onlineEntryURL() else { return }
        let proxy = await coordinator.proxyHeaders(forPairingId: slot.pairingId, serverURL: slot.serverURL)
        guard slots[slot.pairingId] === slot else { return }
        slot.loadOnline(
            entryURL: entryURL,
            proxyHeaders: proxy,
            route: nil,
            reuseIfWarm: false
        )
    }

    fileprivate func handleOnlineLoadFinished(for slot: InstanceWebViewSlot, intakeGeneration: UInt64) async {
        #if DEBUG
        if debugLiveSlot === slot, !slot.isBootCancelled {
            slot.resetKeyboardScrollOffsetIfUnzoomed()
            slot.updateConstraints(currentEnvironment().hostConstraints)
            if slot.markNativeIntakeReady(forGeneration: intakeGeneration) {
                nativeIntakeController?.scheduleFlush()
            }
            return
        }
        #endif
        guard slots[slot.pairingId] === slot, !slot.isBootCancelled else { return }
        let buffered = await coordinator.markOnlineLoadSucceeded(pairingId: slot.pairingId)
        guard slots[slot.pairingId] === slot, !slot.isBootCancelled else { return }
        slot.resetKeyboardScrollOffsetIfUnzoomed()
        slot.updateConstraints(currentEnvironment().hostConstraints)
        for route in buffered {
            slot.emitEvent(kind: "deepLink", payload: route.toJSONValue())
        }
        if slot.markNativeIntakeReady(forGeneration: intakeGeneration),
           activePairingId == slot.pairingId {
            nativeIntakeController?.scheduleFlush()
        }
    }

    fileprivate func handleOnlineLoadFailed(for slot: InstanceWebViewSlot, tlsFailed: Bool) async {
        guard slots[slot.pairingId] === slot else { return }
        let registry = (try? await coordinator.currentRegistry()) ?? .empty
        let reason: FallbackReason = tlsFailed ? .tlsFailed : .serverUnreachable
        if activePairingId == slot.pairingId {
            deactivateActiveSlot()
        }
        if Self.shouldEndLiveActivity(for: reason) {
            endLiveActivityIfUnowned(instanceId: slot.instanceId, excludingPairingId: slot.pairingId)
        }
        delegate?.instanceViewManager(
            self,
            didFallback: slot.pairingId,
            reason: reason,
            registry: registry,
            revoked: false
        )
    }

    fileprivate func performSilentSessionRefresh(for slot: InstanceWebViewSlot) async {
        guard activePairingId == slot.pairingId,
              !slot.isOptimisticBootActive,
              currentEnvironment().isSatisfied else { return }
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
            destroySlot(pairingId: slot.pairingId)
            delegate?.instanceViewManager(self, didFallback: slot.pairingId, reason: .authRequired, registry: registry, revoked: false)
            return false
        case let .revoked(result):
            destroySlot(pairingId: slot.pairingId)
            delegate?.instanceViewManager(self, didFallback: slot.pairingId, reason: .deviceRevoked, registry: result.registry, revoked: true)
            return false
        case let .identityMismatch(registry):
            destroySlot(pairingId: slot.pairingId)
            delegate?.instanceViewManager(self, didFallback: slot.pairingId, reason: .identityMismatch, registry: registry, revoked: false)
            return false
        }
    }

    fileprivate func dispatchImpHost(
        _ request: ImpHostRequest,
        from slot: InstanceWebViewSlot,
        receivedBootGeneration: UInt64?
    ) async throws -> JSONValue {
        #if DEBUG
        if debugLiveSlot === slot {
            switch request {
            case .openInstanceSwitcher:
                delegate?.instanceViewManagerDidRequestSwitcher(self)
                return .object(["ok": .bool(true)])
            case let .openExternal(url):
                let opened = await delegate?.instanceViewManager(self, openExternal: url) ?? false
                return .object(["opened": .bool(opened)])
            case let .statusBarSetStyle(appearance):
                slot.applyStatusBarAppearance(appearance)
                delegate?.instanceViewManager(self, didUpdateStatusBar: appearance)
                return .object(["ok": .bool(true)])
            case let .liveActivity(liveRequest):
                return await liveActivityManager.handleBridgeRequest(
                    liveRequest,
                    instanceId: slot.instanceId,
                    defaultWorkspaceLabel: slot.workspaceLabel,
                    isDemoContext: true
                )
            default:
                throw BridgeError.unknownOp("unsupported_in_demo")
            }
        }
        #endif
        guard slots[slot.pairingId] === slot else {
            throw BridgeError.unauthorizedFrame("Instance view is no longer active")
        }
        switch request {
        case .authGetSessionState:
            let state = await coordinator.sessionState(forPairingId: slot.pairingId)
            return state.toJSONValue()

        case let .switcherSetFrame(spec):
            guard activePairingId == slot.pairingId, let sourceView = slot.switcherSourceView else {
                return .object(["ok": .bool(false)])
            }
            let applied = delegate?.instanceViewManager(
                self,
                setSwitcherFrame: spec,
                from: slot.pairingId,
                sourceView: sourceView
            ) ?? false
            return .object(["ok": .bool(applied)])

        case let .switcherAction(action):
            guard activePairingId == slot.pairingId else {
                return .object(["ok": .bool(false)])
            }
            let performed = delegate?.instanceViewManager(
                self,
                performSwitcherAction: action,
                from: slot.pairingId
            ) ?? false
            return .object(["ok": .bool(performed)])

        case .authRefreshSession:
            // Never transmit Tier 1 tokens or race a second refresh before the parallel
            // optimistic-boot handshake verifies `instance_id` and injects the session cookie.
            if slot.isOptimisticBootActive {
                throw AuthError.offlineOrTransport(
                    message: "Waiting for parallel handshake verification.",
                    tlsFailed: false
                )
            }
            let outcome = try await coordinator.ensureSession(pairingId: slot.pairingId, forceRefresh: true)
            let ok = await handleSessionOutcome(outcome, for: slot)
            return .object(["refreshed": .bool(ok)])

        case .authSignOut:
            let signedOutInstanceId = slot.instanceId
            let result = try await coordinator.disconnect(pairingId: slot.pairingId, attemptServerRevoke: true)
            if !hasAnotherActiveSlot(forInstanceId: signedOutInstanceId, excludingPairingId: slot.pairingId) {
                let trimmed = signedOutInstanceId.trimmingCharacters(in: .whitespacesAndNewlines)
                if lastForegroundInstanceId == trimmed {
                    lastForegroundInstanceId = nil
                }
                await liveActivityManager.endForDisconnect(instanceId: signedOutInstanceId)
            }
            delegate?.instanceViewManager(self, didSignOut: slot.pairingId, result: result)
            return .object(["ok": .bool(true)])

        case .pushGetStatus:
            guard let backgroundEngine else {
                return .object(["status": .string(PushBridgeStatus.unsupported.rawValue)])
            }
            let status = await backgroundEngine.pushStatus(forPairingId: slot.pairingId)
            return .object(["status": .string(status.rawValue)])

        case let .pushEnable(mode):
            guard let backgroundEngine else {
                return .object(["enabled": .bool(false)])
            }
            let result = await backgroundEngine.setPushMode(pairingId: slot.pairingId, mode: mode)
            return .object(["enabled": .bool(result.ok)])

        case .pushDisable:
            if let backgroundEngine {
                _ = await backgroundEngine.setPushMode(pairingId: slot.pairingId, mode: nil)
            }
            return .object(["ok": .bool(true)])

        case let .statusBarSetStyle(appearance):
            slot.applyStatusBarAppearance(appearance)
            if activePairingId == slot.pairingId {
                delegate?.instanceViewManager(self, didUpdateStatusBar: appearance)
            }
            return .object(["ok": .bool(true)])

        case let .liveActivity(liveRequest):
            // Never let a paused/backgrounded LRU WebView hijack the foreground instance's or
            // Demo Mode's Dynamic Island, nor let a backgrounded sibling pairing sharing the
            // same `instance_id` end the foreground pairing's Live Activity.
            let isInactiveSlot = activePairingId != slot.pairingId.lowercased()
            if isInactiveSlot {
                switch liveRequest {
                case .sync:
                    let status = await liveActivityManager.scopedStatus(
                        forInstanceId: slot.instanceId,
                        isDemo: false
                    )
                    return status.toJSONValue()
                case .end where hasAnotherActiveSlot(
                    forInstanceId: slot.instanceId,
                    excludingPairingId: slot.pairingId
                ):
                    let status = await liveActivityManager.scopedStatus(
                        forInstanceId: slot.instanceId,
                        isDemo: false
                    )
                    return status.toJSONValue()
                case .getStatus, .end, .startDemo, .stepDemo, .stopDemo:
                    break
                }
            }
            return await liveActivityManager.handleBridgeRequest(
                liveRequest,
                instanceId: slot.instanceId,
                defaultWorkspaceLabel: slot.workspaceLabel,
                isDemoContext: false,
                pairingId: slot.pairingId
            )

        case .offlineGetWarmPolicy:
            let policy = try await coordinator.warmPolicy(forPairingId: slot.pairingId, environment: currentEnvironment())
            return policy.toJSONValue()

        case let .offlineReportWarm(report):
            guard !slot.isBootCancelled, !slot.isOptimisticBootActive else {
                throw BridgeError.onlineRequired
            }
            // Ensure top-level HTML entry is also cached in WebKit's navigation cache (specs/mobile-native.md).
            let env = currentEnvironment()
            if activePairingId == slot.pairingId, env.isSatisfied, !env.isLowStorage {
                slot.warmTopLevelShellHTML(uiVersion: report.uiVersion)
            }
            let registry = try await coordinator.recordWarm(pairingId: slot.pairingId, report: report)
            delegate?.instanceViewManager(self, didUpdateRegistry: registry)
            return .object(["ok": .bool(true)])

        case let .offlineReportShellState(status, uiVersion, reason, reportedGeneration):
            guard receivedBootGeneration == slot.bootGeneration else {
                return .object(["ok": .bool(true)])
            }
            let resolved = slot.resolveShellStateGeneration(reported: reportedGeneration)
            guard resolved.accepted else {
                return .object(["ok": .bool(true)])
            }
            let effectiveGen = resolved.generation
            await handleBootEvent(for: slot, generation: effectiveGen) {
                $0.handleShellState(status: status, uiVersion: uiVersion, reason: reason, generation: effectiveGen)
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

        case let .backgroundSetBadge(count):
            let ok = await backgroundEngine?.setBadge(
                pairingId: slot.pairingId,
                instanceId: slot.instanceId,
                count: count
            ) ?? false
            return .object(["ok": .bool(ok)])

        case .backgroundClearBadge:
            let ok = await backgroundEngine?.clearBadge(pairingId: slot.pairingId) ?? false
            return .object(["ok": .bool(ok)])

        case .backgroundDrainStagedDeltas:
            let deltas = backgroundEngine?.drainStagedDeltas(
                pairingId: slot.pairingId,
                instanceId: slot.instanceId,
                maxReplyBytes: request.maxReplyBytes
            ) ?? []
            return .object(["deltas": .array(deltas.map { $0.toJSONValue() })])

        case let .backgroundClearStagedDeltas(storeId):
            await backgroundEngine?.clearStagedDeltas(pairingId: slot.pairingId, storeId: storeId)
            return .object(["ok": .bool(true)])

        case let .backgroundHandoffOutbox(items):
            let accepted = await backgroundEngine?.handoffOutbox(
                pairingId: slot.pairingId,
                instanceId: slot.instanceId,
                items: items
            ) ?? false
            return .object(["accepted": .bool(accepted)])

        case .backgroundDrainOutboxReceipts:
            let receipts = await backgroundEngine?.drainOutboxReceipts(
                pairingId: slot.pairingId,
                maxReplyBytes: request.maxReplyBytes
            ) ?? []
            return .object(["receipts": .array(receipts.map { $0.toJSONValue() })])

        case let .openExternal(url):
            let opened = await delegate?.instanceViewManager(self, openExternal: url) ?? false
            return .object(["opened": .bool(opened)])

        case .openInstanceSwitcher:
            delegate?.instanceViewManagerDidRequestSwitcher(self)
            return .object(["ok": .bool(true)])
        }
    }

    // MARK: - LRU Helpers

    private func acquireSlot(
        instance: SavedInstance,
        uuid: UUID,
        serverURL: NormalizedServerURL
    ) -> InstanceWebViewSlot {
        let key = instance.pairingId.lowercased()
        let label = Self.workspaceLabel(for: instance)
        let capabilities = liveActivityManager.capabilities(
            extending: ImpromptuConstants.impHostCapabilities
        )
        let evicted = lru.touch(key)
        for id in evicted {
            evictSlot(id)
        }
        if let existing = slots[key], existing.serverURL == serverURL {
            existing.updateInstanceMetadata(
                instanceId: instance.instanceId,
                workspaceLabel: label,
                capabilities: capabilities,
                serverVersion: instance.handshake.serverVersion
            )
            return existing
        }
        if let stale = slots.removeValue(forKey: key) {
            nativeIntakeController?.revokeSurface(.normalizedZoneB(key))
            let previousInstanceId = stale.instanceId
            stale.teardown()
            if previousInstanceId != instance.instanceId {
                endLiveActivityIfUnowned(instanceId: previousInstanceId, excludingPairingId: key)
            }
        }
        let slot = InstanceWebViewSlot(
            pairingId: key,
            pairingUUID: uuid,
            instanceId: instance.instanceId,
            workspaceLabel: label,
            serverURL: serverURL,
            capabilities: capabilities,
            initialConstraints: currentEnvironment().hostConstraints,
            owner: self
        )
        slot.serverVersion = instance.handshake.serverVersion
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
        #if DEBUG
        closeDebugLiveHost()
        #endif
        let nextInstanceId = slot.instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
        var previousInstanceIdToRelease: String?
        var previousPairingId = ""
        if let prevId = activePairingId, prevId != slot.pairingId, let prev = slots[prevId] {
            prev.cancelInFlightWarm()
            prev.emitEvent(kind: "pause", payload: nil)
            prev.containerView.endEditing(true)
            prev.containerView.isHidden = true
            let prevTrimmed = prev.instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
            if !prevTrimmed.isEmpty && prevTrimmed != nextInstanceId {
                previousInstanceIdToRelease = prevTrimmed
                previousPairingId = prevId
            }
        } else if let priorTrimmed = lastForegroundInstanceId,
                  !priorTrimmed.isEmpty,
                  priorTrimmed != nextInstanceId {
            // Also handles `Instance A -> Zone A switcher -> idle Instance B`, where `activePairingId`
            // was cleared while on the switcher before promoting `slot`.
            previousInstanceIdToRelease = priorTrimmed
        }
        activePairingId = slot.pairingId
        lastForegroundInstanceId = nextInstanceId.isEmpty ? nil : nextInstanceId
        if let previousInstanceIdToRelease {
            // Clear the newly paused instance's Live Activity so switching to an idle instance
            // never leaves a stale previous-workspace Dynamic Island pinned; switching back
            // emits `resume` and immediately re-syncs from live `chrome_summary`.
            endLiveActivityIfUnowned(
                instanceId: previousInstanceIdToRelease,
                excludingPairingId: previousPairingId
            )
        }
        slot.containerView.isHidden = false
        hostContainer.bringSubviewToFront(slot.containerView)
        slot.resetKeyboardScrollOffsetIfUnzoomed()
        slot.updateConstraints(currentEnvironment().hostConstraints)
        delegate?.instanceViewManager(self, didUpdateStatusBar: slot.statusBarAppearance)
    }

    private func evictSlot(_ pairingId: String) {
        guard let slot = slots.removeValue(forKey: pairingId) else { return }
        if activePairingId == pairingId {
            activePairingId = nil
        }
        delegate?.instanceViewManager(self, didLosePageFor: pairingId)
        let evictedInstanceId = slot.instanceId
        // Evicting an idle WebView cancels any in-flight warm and NEVER deletes its
        // persistent WKWebsiteDataStore partition or offline_shell record (specs/mobile-native.md).
        slot.teardown()
        endLiveActivityIfUnowned(instanceId: evictedInstanceId, excludingPairingId: pairingId)
        Task { [coordinator] in
            await coordinator.markWebViewEvicted(pairingId: pairingId)
        }
    }

    func hasAnotherActiveSlot(forInstanceId instanceId: String, excludingPairingId: String) -> Bool {
        let trimmed = instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let activeId = activePairingId,
              activeId != excludingPairingId.lowercased(),
              let activeSlot = slots[activeId] else {
            return false
        }
        return activeSlot.instanceId.trimmingCharacters(in: .whitespacesAndNewlines) == trimmed
    }

    func endLiveActivityIfUnowned(instanceId: String, excludingPairingId: String) {
        let trimmed = instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              !hasAnotherActiveSlot(forInstanceId: trimmed, excludingPairingId: excludingPairingId) else {
            return
        }
        if lastForegroundInstanceId == trimmed {
            lastForegroundInstanceId = nil
        }
        let manager = liveActivityManager
        Task { @MainActor in
            await manager.endForDisconnect(instanceId: trimmed)
        }
    }

    static func shouldEndLiveActivity(for reason: FallbackReason) -> Bool {
        switch reason {
        case .authRequired, .ssoRequired, .deviceRevoked, .identityMismatch, .instanceNotFound, .tlsFailed:
            return true
        default:
            return false
        }
    }
}
