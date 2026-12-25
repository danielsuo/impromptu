import Foundation
import ImpromptuIOSCore
import LocalAuthentication
import SafariServices
import UIKit
import WebKit

/// Root container hosting the trusted bundled Zone A shell (`capacitor://localhost`),
/// the isolated Zone B `InstanceViewManager`, and the always-reachable native escape hatch.
@MainActor
final class RootViewController: UIViewController, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandlerWithReply, InstanceViewManagerDelegate, EmbeddedDemoControllerDelegate {
    private let configuration: AppConfiguration
    private let coordinator: PairingCoordinator
    private let uiBundleChannelConfig: UIBundleChannelConfig
    private let uiBundleManager: UIBundleManager
    private let networkMonitor = NetworkEnvironmentMonitor()
    private let zoneBContainer = UIView()
    private let escapeButton = UIButton(type: .system)
    private lazy var ssoController = SSOAuthController(presenter: self)
    private var instanceManager: InstanceViewManager!
    private var demoController: EmbeddedDemoController!
    private var zoneAWebView: WKWebView!
    private var zoneAReady = false
    private var pendingZoneAEvents: [ZoneANativeEvent] = []
    private var pendingIncomingURLs: [URL] = []
    private struct ActiveOpen {
        let token: UInt64
        let pairingId: String
        let generation: UInt64?
        let probeTask: Task<OptimisticOpenOutcome, Error>?
    }

    private var keyboardHeight: CGFloat = 0
    private var backgroundedAtMs: Int64?
    private var lastMemoryWarningUptime: TimeInterval?
    private var currentOpenToken: UInt64 = 0
    private var activeOpen: ActiveOpen?
    private var lastAutoUIBundleCheckUptime: TimeInterval?
    private var uiBundleChecksInFlight = 0

    init(configuration: AppConfiguration) {
        self.configuration = configuration
        let partitionManager = WebKitPartitionManager()
        let credentialStore = KeychainCredentialStore(
            service: configuration.keychainService
        )
        let registryStore = UserDefaultsRegistryStore()
        let apiClient = ImpromptuAPIClient(appVersion: configuration.appVersion)
        self.coordinator = PairingCoordinator(
            apiClient: apiClient,
            credentialStore: credentialStore,
            registryStore: registryStore,
            partitionManager: partitionManager
        )
        let appSupportURL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory.appendingPathComponent("impromptu-support", isDirectory: true)
        let bundledUIBundleURL = Bundle.main.resourceURL?
            .appendingPathComponent(ImpromptuConstants.bundledUIBundleDirectory, isDirectory: true)
        let channelConfig = UIBundleManager.resolveChannelConfig(infoDictionary: Bundle.main.infoDictionary)
        self.uiBundleChannelConfig = channelConfig
        self.uiBundleManager = UIBundleManager(
            appSupportURL: appSupportURL,
            bundledURL: bundledUIBundleURL,
            appVersion: configuration.appVersion,
            requiredPublicKeyHex: channelConfig.requiredPublicKeyHex,
            defaultManifestURL: channelConfig.defaultManifestURL
        )
        super.init(nibName: nil, bundle: nil)
        let manager = InstanceViewManager(coordinator: coordinator, hostContainer: zoneBContainer)
        manager.delegate = self
        self.instanceManager = manager
        partitionManager.attach(manager: manager)
        let demo = EmbeddedDemoController(
            appVersion: configuration.appVersion,
            uiBundleManager: uiBundleManager,
            hostContainer: zoneBContainer
        )
        demo.delegate = self
        self.demoController = demo
    }

    required init?(coder: NSCoder) {
        nil
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    private static var launchSurfaceColor: UIColor {
        UIColor(named: "LaunchBackground") ?? .systemBackground
    }

    override var preferredStatusBarStyle: UIStatusBarStyle {
        switch overrideUserInterfaceStyle {
        case .dark: return .lightContent
        case .light: return .darkContent
        default: return .default
        }
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        applyTheme(RegistryPrefs().theme)
        view.backgroundColor = Self.launchSurfaceColor
        setupZoneA()
        setupZoneBAndEscapeHatch()
        observeKeyboard()

        networkMonitor.onConnectivityChanged = { [weak self] online in
            guard let self else { return }
            Task { @MainActor in
                await self.instanceManager.handleConnectivityChanged(online: online)
            }
        }
        networkMonitor.start()
        loadZoneA()
    }

    override func viewSafeAreaInsetsDidChange() {
        super.viewSafeAreaInsetsDidChange()
        syncInsets()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        syncInsets()
        scheduleAutomaticUIBundleCheckIfDue()
    }

    override func didReceiveMemoryWarning() {
        super.didReceiveMemoryWarning()
        dispatchMemoryWarning()
    }

    @objc private func handleMemoryWarningNotification(_ notification: Notification) {
        dispatchMemoryWarning()
    }

    private func dispatchMemoryWarning() {
        let now = ProcessInfo.processInfo.systemUptime
        if let last = lastMemoryWarningUptime, now >= last, now - last < 0.05 {
            return
        }
        lastMemoryWarningUptime = now
        instanceManager.handleMemoryWarning()
    }

    // MARK: - Setup

    private func setupZoneA() {
        let wwwRoot = Bundle.main.resourceURL?.appendingPathComponent("www", isDirectory: true)
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .default()
        config.setURLSchemeHandler(ZoneASchemeHandler(wwwRoot: wwwRoot), forURLScheme: ImpromptuConstants.zoneAScheme)
        config.preferences.javaScriptCanOpenWindowsAutomatically = false

        let ucc = WKUserContentController()
        ucc.addScriptMessageHandler(
            WeakScriptMessageHandlerWithReply(delegate: self),
            contentWorld: .page,
            name: ImpromptuConstants.zoneAHandlerName
        )
        config.userContentController = ucc

        let wv = WKWebView(frame: .zero, configuration: config)
        wv.translatesAutoresizingMaskIntoConstraints = false
        wv.navigationDelegate = self
        wv.uiDelegate = self
        wv.scrollView.contentInsetAdjustmentBehavior = .never
        wv.scrollView.keyboardDismissMode = .interactive
        wv.scrollView.bounces = false
        wv.scrollView.alwaysBounceVertical = false
        wv.scrollView.alwaysBounceHorizontal = false
        wv.isOpaque = false
        wv.backgroundColor = Self.launchSurfaceColor
        wv.scrollView.backgroundColor = Self.launchSurfaceColor
        #if DEBUG
        wv.isInspectable = true
        #endif
        self.zoneAWebView = wv

        view.addSubview(wv)
        NSLayoutConstraint.activate([
            wv.topAnchor.constraint(equalTo: view.topAnchor),
            wv.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            wv.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            wv.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
    }

    private func setupZoneBAndEscapeHatch() {
        zoneBContainer.translatesAutoresizingMaskIntoConstraints = false
        zoneBContainer.backgroundColor = Self.launchSurfaceColor
        zoneBContainer.isHidden = true
        view.addSubview(zoneBContainer)

        // Non-spoofable native left-edge swipe returning straight to Zone A (§4.4).
        let edgePan = UIScreenEdgePanGestureRecognizer(target: self, action: #selector(handleEscapeEdgePan(_:)))
        edgePan.edges = .left
        zoneBContainer.addGestureRecognizer(edgePan)

        // Compact, always-reachable native escape-hatch control (44x44pt minimum hit target).
        var btnConfig = UIButton.Configuration.plain()
        btnConfig.image = UIImage(systemName: "server.rack")
        btnConfig.preferredSymbolConfigurationForImage = UIImage.SymbolConfiguration(pointSize: 14, weight: .semibold)
        btnConfig.baseForegroundColor = .label
        btnConfig.background.visualEffect = UIBlurEffect(style: .systemThinMaterial)
        btnConfig.background.cornerRadius = 22
        btnConfig.background.strokeColor = UIColor.separator
        btnConfig.background.strokeWidth = 0.5
        escapeButton.configuration = btnConfig
        escapeButton.translatesAutoresizingMaskIntoConstraints = false
        escapeButton.accessibilityLabel = "Servers and safety menu"
        escapeButton.accessibilityHint = "Switch servers, report an issue, or disconnect from this server."
        escapeButton.isHidden = true
        escapeButton.addTarget(self, action: #selector(didTapEscapeHatch), for: .touchUpInside)
        view.addSubview(escapeButton)

        let guide = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            zoneBContainer.topAnchor.constraint(equalTo: view.topAnchor),
            zoneBContainer.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            zoneBContainer.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            zoneBContainer.bottomAnchor.constraint(equalTo: view.bottomAnchor),

            escapeButton.topAnchor.constraint(equalTo: guide.topAnchor, constant: 6),
            escapeButton.trailingAnchor.constraint(equalTo: guide.trailingAnchor, constant: -8),
            escapeButton.widthAnchor.constraint(equalToConstant: 44),
            escapeButton.heightAnchor.constraint(equalToConstant: 44),
        ])
    }

    private func loadZoneA() {
        guard let url = URL(string: "capacitor://localhost/index.html") else { return }
        zoneAWebView.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData))
    }

    private func observeKeyboard() {
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleKeyboardFrameChange(_:)),
            name: UIResponder.keyboardWillChangeFrameNotification,
            object: nil
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleKeyboardWillHide(_:)),
            name: UIResponder.keyboardWillHideNotification,
            object: nil
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleMemoryWarningNotification(_:)),
            name: UIApplication.didReceiveMemoryWarningNotification,
            object: nil
        )
    }

    @objc private func handleKeyboardFrameChange(_ notification: Notification) {
        guard let frameValue = notification.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? NSValue else {
            return
        }
        let endFrame = view.convert(frameValue.cgRectValue, from: nil)
        let overlap = max(0, view.bounds.maxY - endFrame.minY)
        if overlap != keyboardHeight {
            keyboardHeight = overlap
            syncInsets()
        }
    }

    @objc private func handleKeyboardWillHide(_ notification: Notification) {
        if keyboardHeight != 0 {
            keyboardHeight = 0
            syncInsets()
        }
    }

    private func currentSafeInsets() -> SafeInsets {
        let sa = view.safeAreaInsets
        return SafeInsets(
            top: Double(sa.top),
            right: Double(sa.right),
            bottom: Double(sa.bottom),
            left: Double(sa.left),
            keyboard: Double(keyboardHeight)
        )
    }

    private func syncInsets() {
        let insets = currentSafeInsets()
        instanceManager.updateInsets(insets)
        demoController.updateInsets(insets)
        updateZoneAInsets(insets)
    }

    private func updateZoneAInsets(_ insets: SafeInsets) {
        guard let zoneAWebView, zoneAWebView.url != nil else { return }
        let script = """
        const root = document.documentElement;
        if (root) {
          root.style.setProperty('--imp-inset-top', top + 'px');
          root.style.setProperty('--imp-inset-right', right + 'px');
          root.style.setProperty('--imp-inset-bottom', bottom + 'px');
          root.style.setProperty('--imp-inset-left', left + 'px');
          root.style.setProperty('--imp-inset-kb', keyboard + 'px');
          window.dispatchEvent(new Event('resize'));
        }
        """
        zoneAWebView.callAsyncJavaScript(
            script,
            arguments: [
                "top": insets.top,
                "right": insets.right,
                "bottom": insets.bottom,
                "left": insets.left,
                "keyboard": insets.keyboard,
            ],
            in: nil,
            in: .page
        ) { _ in }
    }

    private func showZoneB() {
        zoneBContainer.isHidden = false
        escapeButton.isHidden = false
        view.bringSubviewToFront(zoneBContainer)
        view.bringSubviewToFront(escapeButton)
        zoneAWebView.isAccessibilityElement = false
        zoneAWebView.accessibilityElementsHidden = true
    }

    private func showZoneA() {
        cancelActiveOpen(advanceToken: true)
        let wasDemoActive = demoController.isActive
        if wasDemoActive {
            Task { @MainActor [weak self] in
                await self?.demoController.close()
            }
        }
        instanceManager.deactivateActiveSlot()
        hideZoneBContainer()
        if wasDemoActive {
            emitZoneAEvent(.demoExited)
        }
    }

    private func hideZoneBContainer() {
        zoneBContainer.isHidden = true
        escapeButton.isHidden = true
        zoneAWebView.accessibilityElementsHidden = false
        updateZoneAInsets(currentSafeInsets())
    }

    private func cancelActiveOpen(advanceToken: Bool) {
        if advanceToken {
            currentOpenToken &+= 1
        }
        guard let prior = activeOpen else { return }
        activeOpen = nil
        prior.probeTask?.cancel()
        if let generation = prior.generation {
            instanceManager.cancelOptimisticBoot(pairingId: prior.pairingId, generation: generation)
            let pairingId = prior.pairingId
            Task { [coordinator] in
                await coordinator.cancelOptimisticOpen(pairingId: pairingId, generation: generation)
            }
        }
    }

    private func clearActiveOpen(token: UInt64) {
        if activeOpen?.token == token {
            activeOpen = nil
        }
    }

    private func applyTheme(_ theme: ThemePreference) {
        switch theme {
        case .system: overrideUserInterfaceStyle = .unspecified
        case .light: overrideUserInterfaceStyle = .light
        case .dark: overrideUserInterfaceStyle = .dark
        }
        viewIfLoaded?.window?.overrideUserInterfaceStyle = overrideUserInterfaceStyle
        setNeedsStatusBarAppearanceUpdate()
    }

    // MARK: - Scene Lifecycle & Deep Links

    func handleSceneDidEnterBackground() {
        // Use wall-clock ms because ProcessInfo.systemUptime pauses during iOS deep sleep.
        backgroundedAtMs = EpochClock.nowMs()
        instanceManager.handlePause()
    }

    func handleSceneDidBecomeActive() {
        guard let started = backgroundedAtMs else { return }
        backgroundedAtMs = nil
        let hiddenMs = max(0, EpochClock.nowMs() - started)
        Task { @MainActor in
            await instanceManager.handleResume(hiddenMs: hiddenMs)
        }
        scheduleAutomaticUIBundleCheckIfDue()
    }

    func handleIncomingURL(_ url: URL) {
        guard isViewLoaded else {
            pendingIncomingURLs.append(url)
            return
        }
        guard let parsed = try? ImpromptuURI.parse(url.absoluteString) else {
            return
        }
        switch parsed {
        case let .pair(rawURI, _, _, _):
            // Always route pairing URIs to Zone A for mandatory exact-origin confirmation (§4.2).
            showZoneA()
            emitZoneAEvent(.pairURI(uri: rawURI))

        case let .open(instanceId, route):
            Task { @MainActor in
                await self.routeOpenDeepLink(instanceId: instanceId, route: route)
            }

        case .authCallback:
            // Handled directly by ASWebAuthenticationSession.
            break
        }
    }

    private func routeOpenDeepLink(instanceId: String, route: InstanceRoute) async {
        guard let snapshot = try? await coordinator.loadReconciledRegistry() else { return }
        let matches = snapshot.registry.instances(matchingInstanceId: instanceId)
        guard !matches.isEmpty else { return }
        if matches.count == 1, let target = matches.first {
            if await instanceManager.deliverDeepLinkIfActive(pairingId: target.pairingId, route: route) {
                return
            }
            if snapshot.registry.prefs.biometricLock {
                let unlocked = await evaluateBiometric(reason: "Unlock Impromptu to open link")
                guard unlocked else { return }
            }
            showZoneA()
            emitZoneAEvent(.deepLink(instanceId: instanceId, route: route))
            return
        }
        // Multiple pairings share the same instance_id: prompt the user to pick (§5.4).
        let sheet = UIAlertController(
            title: "Choose Server",
            message: "Multiple saved servers match this link.",
            preferredStyle: .actionSheet
        )
        for inst in matches {
            sheet.addAction(UIAlertAction(title: "\(inst.effectiveDisplayName) (\(inst.baseURL))", style: .default) { [weak self] _ in
                guard let self else { return }
                Task { @MainActor in
                    if snapshot.registry.prefs.biometricLock {
                        guard await self.evaluateBiometric(reason: "Unlock Impromptu to open link") else { return }
                    }
                    let outcome = try? await self.openInstance(pairingId: inst.pairingId, mode: .auto, route: route)
                    if let outcome,
                       !outcome.superseded,
                       let obj = outcome.reply.objectValue,
                       obj["state"]?.stringValue == "fallback",
                       let reason = obj["reason"]?.stringValue,
                       let reg = try? await self.coordinator.currentRegistry() {
                        self.showZoneA()
                        self.emitZoneAEvent(.instanceFallback(pairingId: inst.pairingId, reason: reason, registry: reg))
                    }
                }
            })
        }
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        configurePopover(sheet, sourceView: view)
        present(sheet, animated: true)
    }

    // MARK: - Native Escape Hatch (§4.4, §6)

    @objc private func handleEscapeEdgePan(_ recognizer: UIScreenEdgePanGestureRecognizer) {
        guard recognizer.state == .ended else { return }
        let translation = recognizer.translation(in: view).x
        let velocity = recognizer.velocity(in: view).x
        if translation > 72 || velocity > 450 {
            showZoneA()
        }
    }

    @objc private func didTapEscapeHatch() {
        if demoController.isActive {
            presentDemoEscapeSheet()
            return
        }
        guard let pairingId = instanceManager.activePairingId else {
            showZoneA()
            return
        }
        Task { @MainActor [weak self] in
            guard let self else { return }
            let registry = try? await self.coordinator.currentRegistry()
            let instance = registry?.instance(forPairingId: pairingId)
            let sheet = UIAlertController(
                title: instance?.effectiveDisplayName ?? "Impromptu",
                message: instance?.baseURL,
                preferredStyle: .actionSheet
            )
            sheet.addAction(UIAlertAction(title: "Switch Server", style: .default) { [weak self] _ in
                self?.showZoneA()
            })
            sheet.addAction(UIAlertAction(title: "Report Content / Issue", style: .default) { [weak self] _ in
                self?.promptEscapeHatchReport(pairingId: pairingId, baseURL: instance?.baseURL)
            })
            sheet.addAction(UIAlertAction(title: "Disconnect & Revoke", style: .destructive) { [weak self] _ in
                self?.confirmDisconnect(pairingId: pairingId, queuedCount: instance?.queuedOutboxCount ?? 0)
            })
            sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
            self.configurePopover(sheet, sourceView: self.escapeButton)
            self.present(sheet, animated: true)
        }
    }

    private func presentDemoEscapeSheet() {
        Task { @MainActor [weak self] in
            guard let self else { return }
            let bundleStatus = await self.uiBundleManager.status()
            let sourceLabel = bundleStatus.activeSource == .hotReload ? "Live UI" : "Bundled UI"
            let sheet = UIAlertController(
                title: "Demo Workspace",
                message: "Offline sample SQLite Store · \(sourceLabel) \(bundleStatus.activeVersion)",
                preferredStyle: .actionSheet
            )
            sheet.addAction(UIAlertAction(title: "Reset Demo Store", style: .default) { [weak self] _ in
                guard let self else { return }
                Task { @MainActor in
                    _ = await self.demoController.reset()
                }
            })
            if !bundleStatus.pinnedToBundled {
                sheet.addAction(UIAlertAction(title: "Check for UI Update", style: .default) { [weak self] _ in
                    guard let self else { return }
                    Task { @MainActor in
                        _ = await self.performUIBundleCheck(manifestURL: nil)
                    }
                })
            }
            let pinTitle = bundleStatus.pinnedToBundled ? "Allow Live UI Updates" : "Pin to Bundled UI"
            sheet.addAction(UIAlertAction(title: pinTitle, style: .default) { [weak self] _ in
                guard let self else { return }
                Task { @MainActor in
                    if let updated = try? await self.uiBundleManager.setPinnedToBundled(!bundleStatus.pinnedToBundled) {
                        self.emitZoneAEvent(.uiBundleUpdated(status: updated))
                        if updated.pinnedToBundled {
                            await self.demoController.hotReloadActiveBundle(expectedVersion: updated.activeVersion)
                        }
                    }
                }
            })
            sheet.addAction(UIAlertAction(title: "Exit Demo to Servers", style: .destructive) { [weak self] _ in
                self?.showZoneA()
            })
            sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
            self.configurePopover(sheet, sourceView: self.escapeButton)
            self.present(sheet, animated: true)
        }
    }

    private func scheduleAutomaticUIBundleCheckIfDue() {
        guard uiBundleChannelConfig.autoCheckEnabled, uiBundleChecksInFlight == 0 else { return }
        let now = ProcessInfo.processInfo.systemUptime
        if let last = lastAutoUIBundleCheckUptime,
           now - last < ImpromptuConstants.uiBundleAutoCheckMinIntervalSeconds {
            return
        }
        guard networkMonitor.snapshot().isSatisfied else { return }
        lastAutoUIBundleCheckUptime = now
        let targetManifest = uiBundleChannelConfig.defaultManifestURL
        Task { @MainActor [weak self] in
            guard let self else { return }
            _ = await self.performUIBundleCheck(manifestURL: targetManifest)
        }
    }

    private func performUIBundleCheck(manifestURL: String?) async -> UIBundleCheckResult {
        uiBundleChecksInFlight += 1
        defer { uiBundleChecksInFlight = max(0, uiBundleChecksInFlight - 1) }
        let result = await uiBundleManager.checkAndApply(
            manifestURL: manifestURL,
            armBootWatchdog: false
        )
        emitZoneAEvent(.uiBundleUpdated(status: result.status))
        if result.outcome == .updated, demoController.isActive {
            await demoController.hotReloadActiveBundle(expectedVersion: result.status.activeVersion)
        }
        return result
    }

    private func promptEscapeHatchReport(pairingId: String, baseURL: String?) {
        let alert = UIAlertController(
            title: "Report Content or Issue",
            message: "Describe the issue. You can share the report locally or submit it to this server.",
            preferredStyle: .alert
        )
        alert.addTextField { field in
            field.placeholder = "Brief summary"
        }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Continue", style: .default) { [weak self] _ in
            guard let self,
                  let text = alert.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !text.isEmpty else { return }
            Task { @MainActor in
                _ = await self.presentReportIssue(pairingId: pairingId, baseURL: baseURL, summary: text)
            }
        })
        present(alert, animated: true)
    }

    private func confirmDisconnect(pairingId: String, queuedCount: Int) {
        let detail = queuedCount > 0
            ? "This revokes this device, deletes all cached data, and discards \(queuedCount) unsent offline item(s) and any local drafts."
            : "This revokes this device and deletes all local credentials, cached data, and drafts for this server."
        let alert = UIAlertController(title: "Disconnect & Revoke?", message: detail, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Disconnect", style: .destructive) { [weak self] _ in
            guard let self else { return }
            Task { @MainActor in
                if let result = try? await self.coordinator.disconnect(pairingId: pairingId, attemptServerRevoke: true) {
                    await self.clearStalePairedHostUIBundleManifest(remaining: result.registry)
                    self.showZoneA()
                    await self.emitRegistryUpdated(result.registry)
                }
            }
        })
        present(alert, animated: true)
    }

    // MARK: - Zone A Bridge (impZoneA)

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        guard message.name == ImpromptuConstants.zoneAHandlerName else {
            replyHandler(nil, BridgeError.encodeReplyError(code: "unauthorized_frame", message: "Unknown handler."))
            return
        }
        let frame = message.frameInfo.makeFrameContext(webViewURL: zoneAWebView.url)
        let request: ZoneARequest
        do {
            try FrameGuard.verifyZoneA(frame)
            let envelope = try BridgeEnvelope.parse(body: message.body, rejectTier1Keys: true)
            request = try ZoneARequest.decode(envelope)
        } catch let err as BridgeError {
            replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            return
        } catch {
            replyHandler(nil, BridgeError.encodeReplyError(code: "invalid_envelope", message: "Invalid request."))
            return
        }

        Task { @MainActor [weak self] in
            guard let self else {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: "Host unavailable."))
                return
            }
            do {
                let reply = try await self.dispatchZoneA(request)
                try reply.validate(rejectTier1Keys: true)
                replyHandler(reply.toFoundation(), nil)
            } catch let err as PairExchangeError {
                replyHandler(nil, BridgeError.encodeReplyError(code: err.code.rawValue, message: err.message))
            } catch let err as BridgeError {
                replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            } catch {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: error.localizedDescription))
            }
        }
    }

    private func dispatchZoneA(_ request: ZoneARequest) async throws -> JSONValue {
        switch request {
        case .registryLoad:
            let snapshot = try await coordinator.loadReconciledRegistry()
            applyTheme(snapshot.registry.prefs.theme)
            if !snapshot.repairRequiredPairingIds.isEmpty {
                Task { @MainActor [weak self] in
                    await Task.yield()
                    guard let self else { return }
                    for repairId in snapshot.repairRequiredPairingIds {
                        self.emitZoneAEvent(.instanceFallback(
                            pairingId: repairId,
                            reason: FallbackReason.authRequired.wireValue,
                            registry: snapshot.registry
                        ))
                    }
                }
            }
            return snapshot.toJSONValue()

        case let .registrySave(registry):
            let saved = try await coordinator.saveRegistry(registry)
            applyTheme(saved.prefs.theme)
            return .object(["ok": .bool(true)])

        case let .serverProbe(baseURL, timeoutMs):
            let result = await coordinator.probeServer(rawBaseURL: baseURL, timeoutMs: timeoutMs)
            return result.toJSONValue()

        case .pairScanQR:
            let uri = await presentQRScanner()
            return .object(["uri": uri.map(JSONValue.string) ?? .null])

        case let .pairExchange(pairingId, baseURL, expectedInstanceId, code, deviceLabel):
            let result = try await coordinator.exchangePairing(
                pairingId: pairingId,
                serverURL: baseURL,
                expectedInstanceId: expectedInstanceId,
                code: code,
                deviceLabel: deviceLabel
            )
            return result.toJSONValue()

        case let .instanceOpen(pairingId, mode, route):
            return try await openInstance(pairingId: pairingId, mode: mode, route: route).reply

        case let .instanceDisconnect(pairingId):
            let result = try await coordinator.disconnect(pairingId: pairingId, attemptServerRevoke: true)
            await clearStalePairedHostUIBundleManifest(remaining: result.registry)
            if instanceManager.activePairingId == nil {
                showZoneA()
            }
            return result.toJSONValue()

        case let .authOpenSSO(baseURL, pairingId, oidc):
            let completed = await ssoController.openSSO(
                serverURL: baseURL,
                pairingId: pairingId,
                oidc: oidc,
                coordinator: coordinator
            )
            if completed, oidc, let registry = try? await coordinator.currentRegistry() {
                await emitRegistryUpdated(registry)
            }
            return .object(["completed": .bool(completed)])

        case let .systemOpenExternal(url):
            let opened = await presentExternalURL(url)
            return .object(["opened": .bool(opened)])

        case let .systemReportIssue(pairingId, baseURL, summary):
            let submitted = await presentReportIssue(pairingId: pairingId, baseURL: baseURL, summary: summary)
            return .object(["submitted": .bool(submitted)])

        case let .biometricUnlock(reason):
            let unlocked = await evaluateBiometric(reason: reason)
            return .object(["unlocked": .bool(unlocked)])

        case .demoOpen:
            cancelActiveOpen(advanceToken: true)
            instanceManager.deactivateActiveSlot()
            let reply = await demoController.open()
            if reply.objectValue?["state"]?.stringValue == "opened" {
                demoController.updateInsets(currentSafeInsets())
                showZoneB()
            }
            return reply

        case .demoReset:
            let wasActive = demoController.isActive
            let reply = await demoController.reset()
            if !wasActive && reply.objectValue?["state"]?.stringValue == "opened" {
                // Keep Zone A visible when reset is triggered from Settings.
                await demoController.close()
            }
            return reply

        case .demoExit:
            await demoController.close()
            showZoneA()
            return .object(["ok": .bool(true)])

        case .uiBundleStatus:
            return (await uiBundleManager.status()).toJSONValue()

        case let .uiBundleCheck(manifestURL):
            return (await performUIBundleCheck(manifestURL: manifestURL)).toJSONValue()

        case let .uiBundleSetPinned(pinned):
            let updated = try await uiBundleManager.setPinnedToBundled(pinned)
            emitZoneAEvent(.uiBundleUpdated(status: updated))
            if pinned && demoController.isActive {
                await demoController.hotReloadActiveBundle(expectedVersion: updated.activeVersion)
            }
            return updated.toJSONValue()

        case .uiBundleReset:
            let updated = try await uiBundleManager.resetToBundled()
            emitZoneAEvent(.uiBundleUpdated(status: updated))
            if demoController.isActive {
                await demoController.hotReloadActiveBundle(expectedVersion: updated.activeVersion)
            }
            return updated.toJSONValue()
        }
    }

    private func openInstance(
        pairingId: String,
        mode: InstanceOpenMode,
        route: InstanceRoute?
    ) async throws -> (reply: JSONValue, superseded: Bool) {
        cancelActiveOpen(advanceToken: true)
        let openToken = currentOpenToken
        let canonical = pairingId.lowercased()
        activeOpen = ActiveOpen(token: openToken, pairingId: canonical, generation: nil, probeTask: nil)
        let env = networkMonitor.snapshot()

        let initial = try await coordinator.beginOpen(
            pairingId: pairingId,
            mode: mode,
            route: route,
            environment: env
        )
        guard openToken == currentOpenToken else {
            return await cancelledOpenReply()
        }

        switch initial {
        case let .openOptimistic(instance, serverURL, shellURL, _, _, timeoutSeconds, generation, registry):
            return try await runOptimisticOpen(
                openToken: openToken,
                instance: instance,
                serverURL: serverURL,
                shellURL: shellURL,
                timeoutSeconds: timeoutSeconds,
                generation: generation,
                route: route,
                initialRegistry: registry
            )

        case let .openOffline(instance, serverURL, shellURL, _, timeoutSeconds, generation, registry):
            activeOpen = ActiveOpen(token: openToken, pairingId: instance.pairingId, generation: generation, probeTask: nil)
            return await runOfflineOpen(
                openToken: openToken,
                instance: instance,
                serverURL: serverURL,
                shellURL: shellURL,
                timeoutSeconds: timeoutSeconds,
                generation: generation,
                registry: registry
            )

        case let .awaitOnlineProbe(generation):
            activeOpen = ActiveOpen(token: openToken, pairingId: canonical, generation: generation, probeTask: nil)
            let plan = try await coordinator.prepareOpen(
                pairingId: pairingId,
                mode: mode,
                route: route,
                environment: env,
                expectedOpenGeneration: generation
            )
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
            switch plan {
            case let .openOnline(instance, serverURL, entryURL, session, registry):
                if demoController.isActive {
                    await demoController.close()
                    guard openToken == currentOpenToken else {
                        return await cancelledOpenReply()
                    }
                }
                await recordDefaultUIBundleManifest(for: serverURL)
                guard openToken == currentOpenToken else {
                    return await cancelledOpenReply()
                }
                await instanceManager.openOnline(
                    instance: instance,
                    serverURL: serverURL,
                    entryURL: entryURL,
                    session: session,
                    route: route,
                    isCurrent: { [weak self] in self?.currentOpenToken == openToken }
                )
                guard openToken == currentOpenToken else {
                    return await cancelledOpenReply()
                }
                clearActiveOpen(token: openToken)
                showZoneB()
                return (openedReply(state: "opened_online", registry: registry), false)

            case let .openOffline(instance, serverURL, shellURL, _, timeoutSeconds, registry):
                let bootGen = await coordinator.currentBootGeneration(pairingId: instance.pairingId)
                guard openToken == currentOpenToken else {
                    return await cancelledOpenReply()
                }
                activeOpen = ActiveOpen(token: openToken, pairingId: instance.pairingId, generation: bootGen, probeTask: nil)
                return await runOfflineOpen(
                    openToken: openToken,
                    instance: instance,
                    serverURL: serverURL,
                    shellURL: shellURL,
                    timeoutSeconds: timeoutSeconds,
                    generation: bootGen,
                    registry: registry
                )

            case let .fallback(reason, registry, revoked):
                clearActiveOpen(token: openToken)
                showZoneA()
                if revoked {
                    await clearStalePairedHostUIBundleManifest(remaining: registry)
                    await emitRegistryUpdated(registry)
                }
                return (fallbackReply(reason: reason, registry: registry), false)
            }

        case let .fallback(reason, registry, revoked):
            clearActiveOpen(token: openToken)
            showZoneA()
            if revoked {
                await clearStalePairedHostUIBundleManifest(remaining: registry)
                await emitRegistryUpdated(registry)
            }
            return (fallbackReply(reason: reason, registry: registry), false)
        }
    }

    private func runOptimisticOpen(
        openToken: UInt64,
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        generation: UInt64,
        route: InstanceRoute?,
        initialRegistry: InstanceRegistry
    ) async throws -> (reply: JSONValue, superseded: Bool) {
        activeOpen = ActiveOpen(token: openToken, pairingId: instance.pairingId, generation: generation, probeTask: nil)
        if demoController.isActive {
            await demoController.close()
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
        }
        showZoneB()
        let mounted = await instanceManager.beginOptimisticOpen(
            instance: instance,
            serverURL: serverURL,
            shellURL: shellURL,
            timeoutSeconds: timeoutSeconds,
            generation: generation
        )
        guard openToken == currentOpenToken else {
            return await cancelledOpenReply()
        }
        guard mounted else {
            showZoneA()
            return (fallbackReply(reason: .instanceNotFound, registry: initialRegistry), false)
        }

        let pairingId = instance.pairingId
        let probeTask = Task<OptimisticOpenOutcome, Error> { [coordinator] in
            try await coordinator.completeOptimisticOpen(
                pairingId: pairingId,
                generation: generation,
                route: route
            )
        }
        activeOpen = ActiveOpen(token: openToken, pairingId: pairingId, generation: generation, probeTask: probeTask)

        let probeOutcome: OptimisticOpenOutcome
        do {
            probeOutcome = try await probeTask.value
        } catch {
            if openToken != currentOpenToken || error is CancellationError {
                return await cancelledOpenReply()
            }
            showZoneA()
            throw error
        }
        guard openToken == currentOpenToken else {
            return await cancelledOpenReply()
        }

        switch probeOutcome {
        case let .promoteOnline(updatedInstance, srv, entryURL, session, promotion, _, updatedRegistry):
            if case .stale = promotion {
                return await cancelledOpenReply()
            }
            await recordDefaultUIBundleManifest(for: srv)
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
            switch promotion {
            case .stale:
                return await cancelledOpenReply()

            case let .promoted(bufferedRoutes):
                return await finishOptimisticPromotion(
                    openToken: openToken,
                    instance: updatedInstance,
                    serverURL: srv,
                    entryURL: entryURL,
                    session: session,
                    generation: generation,
                    route: route,
                    bufferedRoutes: bufferedRoutes,
                    registry: updatedRegistry
                )

            case .awaitingShellReady:
                return await finishOptimisticPromotion(
                    openToken: openToken,
                    instance: updatedInstance,
                    serverURL: srv,
                    entryURL: entryURL,
                    session: session,
                    generation: generation,
                    route: route,
                    bufferedRoutes: [],
                    registry: updatedRegistry
                )

            case .loadOnlineFallback:
                await instanceManager.openOnline(
                    instance: updatedInstance,
                    serverURL: srv,
                    entryURL: entryURL,
                    session: session,
                    route: route,
                    isCurrent: { [weak self] in self?.currentOpenToken == openToken }
                )
                guard openToken == currentOpenToken else {
                    return await cancelledOpenReply()
                }
                clearActiveOpen(token: openToken)
                showZoneB()
                return (openedReply(state: "opened_online", registry: updatedRegistry), false)
            }

        case let .stayOffline(latestRegistry):
            let shellOutcome = await instanceManager.awaitOfflineOpen(
                pairingId: pairingId,
                generation: generation
            )
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
            instanceManager.settleOptimisticOffline(pairingId: pairingId, generation: generation)
            clearActiveOpen(token: openToken)
            switch shellOutcome {
            case .opened:
                return (openedReply(state: "opened_offline", registry: latestRegistry), false)
            case let .fallback(reason, updatedRegistry):
                showZoneA()
                return (fallbackReply(reason: reason, registry: updatedRegistry), false)
            case .cancelled:
                return await cancelledOpenReply()
            }

        case let .abort(reason, updatedRegistry, revoked):
            clearActiveOpen(token: openToken)
            instanceManager.destroySlot(pairingId: pairingId)
            showZoneA()
            if revoked {
                await clearStalePairedHostUIBundleManifest(remaining: updatedRegistry)
                await emitRegistryUpdated(updatedRegistry)
            }
            return (fallbackReply(reason: reason, registry: updatedRegistry), false)

        case .cancelled:
            return await cancelledOpenReply()
        }
    }

    private func finishOptimisticPromotion(
        openToken: UInt64,
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        entryURL: URL,
        session: SessionMintResult?,
        generation: UInt64,
        route: InstanceRoute?,
        bufferedRoutes: [InstanceRoute],
        registry: InstanceRegistry
    ) async -> (reply: JSONValue, superseded: Bool) {
        var injected = false
        if let session {
            injected = await instanceManager.injectSessionCookie(
                session,
                pairingId: instance.pairingId,
                generation: generation
            )
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
        }
        let shellOutcome = await instanceManager.awaitOfflineOpen(
            pairingId: instance.pairingId,
            generation: generation
        )
        guard openToken == currentOpenToken else {
            return await cancelledOpenReply()
        }
        switch shellOutcome {
        case .opened:
            let promoted = instanceManager.promoteOptimisticOpen(
                pairingId: instance.pairingId,
                generation: generation,
                bufferedRoutes: bufferedRoutes
            )
            if !promoted {
                await instanceManager.openOnline(
                    instance: instance,
                    serverURL: serverURL,
                    entryURL: entryURL,
                    session: injected ? nil : session,
                    route: route,
                    isCurrent: { [weak self] in self?.currentOpenToken == openToken }
                )
                guard openToken == currentOpenToken else {
                    return await cancelledOpenReply()
                }
            }
            clearActiveOpen(token: openToken)
            showZoneB()
            return (openedReply(state: "opened_online", registry: registry), false)

        case .fallback:
            await instanceManager.openOnline(
                instance: instance,
                serverURL: serverURL,
                entryURL: entryURL,
                session: injected ? nil : session,
                route: route,
                isCurrent: { [weak self] in self?.currentOpenToken == openToken }
            )
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
            clearActiveOpen(token: openToken)
            showZoneB()
            let latest = (try? await coordinator.currentRegistry()) ?? registry
            return (openedReply(state: "opened_online", registry: latest), false)

        case .cancelled:
            return await cancelledOpenReply()
        }
    }

    private func runOfflineOpen(
        openToken: UInt64,
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        timeoutSeconds: TimeInterval,
        generation: UInt64?,
        registry: InstanceRegistry
    ) async -> (reply: JSONValue, superseded: Bool) {
        if demoController.isActive {
            await demoController.close()
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
        }
        showZoneB()
        let outcome = await instanceManager.openOffline(
            instance: instance,
            serverURL: serverURL,
            shellURL: shellURL,
            timeoutSeconds: timeoutSeconds,
            generation: generation,
            registry: registry
        )
        guard openToken == currentOpenToken else {
            return await cancelledOpenReply()
        }
        clearActiveOpen(token: openToken)
        switch outcome {
        case .opened:
            return (openedReply(state: "opened_offline", registry: registry), false)
        case let .fallback(reason, updatedRegistry):
            showZoneA()
            return (fallbackReply(reason: reason, registry: updatedRegistry), false)
        case .cancelled:
            return await cancelledOpenReply()
        }
    }

    private func recordDefaultUIBundleManifest(for serverURL: NormalizedServerURL) async {
        if !uiBundleChannelConfig.autoCheckEnabled,
           let hostManifest = UIBundleManager.pairedHostManifestURL(serverBaseURL: serverURL.baseURLString) {
            try? await uiBundleManager.setDefaultManifestURL(hostManifest)
        }
    }

    private func clearStalePairedHostUIBundleManifest(remaining registry: InstanceRegistry) async {
        guard !uiBundleChannelConfig.autoCheckEnabled,
              let current = (await uiBundleManager.status()).manifestURL else {
            return
        }
        let stillPaired = registry.instances.contains {
            UIBundleManager.pairedHostManifestURL(serverBaseURL: $0.baseURL) == current
        }
        if !stillPaired {
            try? await uiBundleManager.setDefaultManifestURL(nil)
            emitZoneAEvent(.uiBundleUpdated(status: await uiBundleManager.status()))
        }
    }

    private func openedReply(state: String, registry: InstanceRegistry) -> JSONValue {
        .object([
            "state": .string(state),
            "registry": registry.toJSONValue(),
        ])
    }

    private func fallbackReply(reason: FallbackReason, registry: InstanceRegistry) -> JSONValue {
        .object([
            "state": .string("fallback"),
            "reason": .string(reason.wireValue),
            "registry": registry.toJSONValue(),
        ])
    }

    private func cancelledOpenReply() async -> (reply: JSONValue, superseded: Bool) {
        let registry = (try? await coordinator.currentRegistry()) ?? .empty
        return (
            .object([
                "state": .string("fallback"),
                "reason": .string("Open request was cancelled."),
                "registry": registry.toJSONValue(),
            ]),
            true
        )
    }

    private func emitRegistryUpdated(_ registry: InstanceRegistry) async {
        let credIds = (try? await coordinator.listCredentialPairingIds()) ?? []
        emitZoneAEvent(.registryUpdated(registry: registry, credentialPairingIds: credIds))
    }

    private func emitZoneAEvent(_ event: ZoneANativeEvent) {
        guard zoneAReady else {
            pendingZoneAEvents.append(event)
            return
        }
        let detail = event.toJSONValue()
        guard (try? detail.validate(rejectTier1Keys: true)) != nil else { return }
        let script = "window.dispatchEvent(new CustomEvent(name, { detail: detail }));"
        zoneAWebView.callAsyncJavaScript(
            script,
            arguments: [
                "name": ImpromptuConstants.zoneAEventName,
                "detail": detail.toFoundation(),
            ],
            in: nil,
            in: .page
        ) { _ in }
    }

    // MARK: - Zone A WKNavigationDelegate / WKUIDelegate (allowNavigation: [])

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.cancel)
            return
        }
        if navigationAction.targetFrame?.isMainFrame == true,
           FrameGuard.allowsZoneAMainFrameNavigation(to: url) {
            decisionHandler(.allow)
            return
        }
        decisionHandler(.cancel)
        if navigationAction.navigationType == .linkActivated,
           let safe = NormalizedServerURL.validateExternalURL(url.absoluteString) {
            Task { @MainActor [weak self] in
                _ = await self?.presentExternalURL(safe)
            }
        }
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        updateZoneAInsets(currentSafeInsets())
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        zoneAReady = true
        updateZoneAInsets(currentSafeInsets())
        let queuedEvents = pendingZoneAEvents
        pendingZoneAEvents.removeAll()
        for event in queuedEvents {
            emitZoneAEvent(event)
        }
        let queuedURLs = pendingIncomingURLs
        pendingIncomingURLs.removeAll()
        for url in queuedURLs {
            handleIncomingURL(url)
        }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        zoneAReady = false
        loadZoneA()
    }

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url,
           let safe = NormalizedServerURL.validateExternalURL(url.absoluteString) {
            Task { @MainActor [weak self] in
                _ = await self?.presentExternalURL(safe)
            }
        }
        return nil
    }

    // MARK: - EmbeddedDemoControllerDelegate

    func embeddedDemoDidRequestExternalURL(_ url: URL) {
        guard let safe = NormalizedServerURL.validateExternalURL(url.absoluteString) else { return }
        Task { @MainActor [weak self] in
            _ = await self?.presentExternalURL(safe)
        }
    }

    func embeddedDemoDidUpdateUIBundle(_ status: UIBundleStatus) {
        emitZoneAEvent(.uiBundleUpdated(status: status))
    }

    // MARK: - InstanceViewManagerDelegate

    func instanceViewManager(_ manager: InstanceViewManager, openExternal url: URL) async -> Bool {
        await presentExternalURL(url)
    }

    func instanceViewManager(_ manager: InstanceViewManager, shareOutTitle title: String?, text: String?, url: URL?) async -> Bool {
        var items: [Any] = []
        if let text, !text.isEmpty {
            items.append(text)
        } else if let title, !title.isEmpty {
            items.append(title)
        }
        if let url {
            items.append(url)
        }
        guard !items.isEmpty else { return false }
        return await presentShareSheet(items: items)
    }

    func instanceViewManager(_ manager: InstanceViewManager, triggerHaptic kind: HapticKind) {
        switch kind {
        case .selection:
            UISelectionFeedbackGenerator().selectionChanged()
        case .light:
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
        case .medium:
            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        case .success:
            UINotificationFeedbackGenerator().notificationOccurred(.success)
        case .error:
            UINotificationFeedbackGenerator().notificationOccurred(.error)
        }
    }

    func instanceViewManagerDidRequestSwitcher(_ manager: InstanceViewManager) {
        showZoneA()
    }

    func instanceViewManager(_ manager: InstanceViewManager, didDetachActiveSlot pairingId: String) {
        // Hide Zone B immediately when a wipe detaches the active WKWebView without cancelling
        // the in-flight probe task that is finishing the wipe and reporting its typed abort.
        if manager.activePairingId == nil && !demoController.isActive {
            hideZoneBContainer()
        }
    }

    func instanceViewManager(
        _ manager: InstanceViewManager,
        didFallback pairingId: String,
        reason: FallbackReason,
        registry: InstanceRegistry,
        revoked: Bool
    ) {
        let key = pairingId.lowercased()
        let isForeground = !demoController.isActive
            && (manager.activePairingId == nil || manager.activePairingId == key)
            && (activeOpen == nil || activeOpen?.pairingId == key)
        if revoked {
            Task { @MainActor in
                await clearStalePairedHostUIBundleManifest(remaining: registry)
                await emitRegistryUpdated(registry)
            }
        }
        guard isForeground else { return }
        showZoneA()
        emitZoneAEvent(.instanceFallback(pairingId: pairingId, reason: reason.wireValue, registry: registry))
    }

    func instanceViewManager(_ manager: InstanceViewManager, didUpdateRegistry registry: InstanceRegistry) {
        Task { @MainActor in
            await emitRegistryUpdated(registry)
        }
    }

    func instanceViewManager(_ manager: InstanceViewManager, didSignOut pairingId: String, result: DisconnectResult) {
        showZoneA()
        Task { @MainActor in
            await clearStalePairedHostUIBundleManifest(remaining: result.registry)
            await emitRegistryUpdated(result.registry)
        }
    }

    func instanceViewManagerCurrentEnvironment(_ manager: InstanceViewManager) -> NetworkEnvironment {
        networkMonitor.snapshot()
    }

    func instanceViewManagerCurrentInsets(_ manager: InstanceViewManager) -> SafeInsets {
        currentSafeInsets()
    }

    // MARK: - Native Modals & System Helpers

    private func presentQRScanner() async -> String? {
        guard presentedViewController == nil else { return nil }
        return await withCheckedContinuation { continuation in
            let scanner = QRScannerViewController { uri in
                continuation.resume(returning: uri)
            }
            present(scanner, animated: true)
        }
    }

    private func presentExternalURL(_ url: URL) async -> Bool {
        guard let safe = NormalizedServerURL.validateExternalURL(url.absoluteString) else {
            return false
        }
        let safari = SFSafariViewController(url: safe)
        safari.dismissButtonStyle = .done
        let host = topPresenter()
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            host.present(safari, animated: true) {
                continuation.resume()
            }
        }
        return true
    }

    private func presentShareSheet(items: [Any]) async -> Bool {
        let host = topPresenter()
        return await withCheckedContinuation { continuation in
            let activity = UIActivityViewController(activityItems: items, applicationActivities: nil)
            activity.completionWithItemsHandler = { _, completed, _, _ in
                continuation.resume(returning: completed)
            }
            configurePopover(activity, sourceView: host.view)
            host.present(activity, animated: true)
        }
    }

    private func presentReportIssue(pairingId: String?, baseURL: String?, summary: String) async -> Bool {
        let reportText = [
            "Impromptu iOS Report (v\(configuration.appVersion))",
            baseURL.flatMap { $0.isEmpty ? nil : "Server: \($0)" },
            "Summary: \(summary)",
        ].compactMap { $0 }.joined(separator: "\n")

        let host = topPresenter()
        return await withCheckedContinuation { continuation in
            let sheet = UIAlertController(
                title: "Submit Report",
                message: "Choose where to send this report. AI outputs come from your chosen server.",
                preferredStyle: .actionSheet
            )
            if let pairingId {
                sheet.addAction(UIAlertAction(title: "Send to Server", style: .default) { [weak self] _ in
                    guard let self else {
                        continuation.resume(returning: false)
                        return
                    }
                    Task { @MainActor in
                        let sent = await self.coordinator.submitIssueReportToServer(pairingId: pairingId, summary: summary)
                        continuation.resume(returning: sent)
                    }
                })
            }
            sheet.addAction(UIAlertAction(title: "Share / Save Report", style: .default) { [weak self] _ in
                guard let self else {
                    continuation.resume(returning: false)
                    return
                }
                Task { @MainActor in
                    let shared = await self.presentShareSheet(items: [reportText])
                    continuation.resume(returning: shared)
                }
            })
            sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in
                continuation.resume(returning: false)
            })
            configurePopover(sheet, sourceView: host.view)
            host.present(sheet, animated: true)
        }
    }

    private func evaluateBiometric(reason: String) async -> Bool {
        let context = LAContext()
        var error: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) else {
            return false
        }
        return await withCheckedContinuation { continuation in
            context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) { success, _ in
                continuation.resume(returning: success)
            }
        }
    }

    private func topPresenter() -> UIViewController {
        var current: UIViewController = self
        while let next = current.presentedViewController, !next.isBeingDismissed {
            current = next
        }
        return current
    }

    private func configurePopover(_ controller: UIViewController, sourceView: UIView) {
        if let popover = controller.popoverPresentationController {
            popover.sourceView = sourceView
            popover.sourceRect = CGRect(x: sourceView.bounds.midX, y: sourceView.bounds.midY, width: 1, height: 1)
            popover.permittedArrowDirections = sourceView === escapeButton ? [.up, .right] : []
        }
    }
}
