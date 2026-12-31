import Foundation
import ImpromptuIOSCore
import LocalAuthentication
import SafariServices
import UIKit
import WebKit

/// Root container hosting the trusted bundled Zone A shell (`capacitor://localhost`),
/// the isolated Zone B `InstanceViewManager`, and the always-reachable native escape hatch.
@MainActor
final class RootViewController: UIViewController, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandlerWithReply, UIScrollViewDelegate, InstanceViewManagerDelegate, EmbeddedDemoControllerDelegate, BackgroundEngineHostDelegate, NativeIntakeHost {
    private let configuration: AppConfiguration
    private let backgroundEngine: BackgroundEngineController
    private let coordinator: PairingCoordinator
    private let uiBundleChannelConfig: UIBundleChannelConfig
    private let uiBundleManager: UIBundleManager
    private let uiBundleUpdateCoordinator: UIBundleUpdateCoordinator
    private let liveActivityManager: LiveActivityManager
    private let directStoreCoordinator: DirectStoreAppCoordinator
    private let nativeIntakeController: NativeIntakeController
    private let networkMonitor = NetworkEnvironmentMonitor()
    private let zoneBContainer = UIView()
    private let uiBundleBannerView = UIVisualEffectView(effect: UIBlurEffect(style: .systemChromeMaterial))
    private let uiBundleBannerLabel = UILabel()
    private let uiBundleReloadButton = UIButton(type: .system)
    private let uiBundleDismissButton = UIButton(type: .system)
    private lazy var ssoController = SSOAuthController(presenter: self)
    private var instanceManager: InstanceViewManager!
    private var demoController: EmbeddedDemoController!
    private let bundledZoneARootURL = Bundle.main.resourceURL?
        .appendingPathComponent(ImpromptuConstants.bundledZoneADirectory, isDirectory: true)
        .standardizedFileURL
    private var zoneASchemeHandler: ZoneASchemeHandler!
    private var zoneAWebView: WKWebView!
    private var zoneAReady = false
    private var zoneANativeIntakeReady = false
    private var isOpeningDemo = false
    private var zoneAResolveGeneration: UInt64 = 0
    private var zoneALoadGeneration: UInt64 = 0
    private var zoneACurrentNavigation: WKNavigation?
    private var zoneACurrentLoadCommitted = false
    private var zoneALoadedSource: UIBundleSource = .bundled
    private var zoneALoadedVersion: String?
    private var zoneALoadedRootURL: URL?
    private var zoneADidLoadRegistryForCurrentLoad = false
    private var zoneAEnteredAutoOpenForCurrentLoad = false
    private var zoneABootWatchdogTask: Task<Void, Never>?
    private var zoneAReloadPendingOnShow = false
    private var pendingZoneAEvents: [ZoneANativeEvent] = []
    private var pendingIncomingURLs: [URL] = []
    private struct ActiveOpen {
        let token: UInt64
        let pairingId: String
        let generation: UInt64?
        let probeTask: Task<OptimisticOpenOutcome, Error>?
    }

    private let initialTheme: ThemePreference
    private var activeZoneBStatusBar: StatusBarAppearance?
    private var keyboardHeight: CGFloat = 0
    private var isResettingZoneAScrollOffset = false
    private var backgroundedAtMs: Int64?
    private var lastMemoryWarningUptime: TimeInterval?
    private var currentOpenToken: UInt64 = 0
    private var activeOpen: ActiveOpen?
    private var awaitingInitialPathForColdLaunch = false
    private var showingManualUIBundleFeedback = false
    private var uiBundleBannerHideTask: Task<Void, Never>?

    init(
        configuration: AppConfiguration,
        liveActivityManager: LiveActivityManager? = nil,
        backgroundEngine: BackgroundEngineController? = nil
    ) {
        let engine = backgroundEngine ?? .shared
        let liveManager = liveActivityManager ?? .shared
        self.configuration = configuration
        self.backgroundEngine = engine
        self.liveActivityManager = liveManager
        let partitionManager = WebKitPartitionManager()
        let credentialStore = engine.credentialStore
        let registryStore = engine.registryStore
        self.initialTheme = (try? registryStore.load().prefs.theme) ?? RegistryPrefs().theme
        let apiClient = engine.apiClient
        self.coordinator = PairingCoordinator(
            apiClient: apiClient,
            credentialStore: credentialStore,
            registryStore: registryStore,
            partitionManager: partitionManager
        )
        let appSupportURL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory.appendingPathComponent("impromptu-support", isDirectory: true)
        self.uiBundleChannelConfig = engine.uiBundleChannelConfig
        self.uiBundleManager = engine.uiBundleManager
        self.uiBundleUpdateCoordinator = UIBundleUpdateCoordinator(
            manager: engine.uiBundleManager,
            channelConfig: engine.uiBundleChannelConfig
        )
        self.directStoreCoordinator = DirectStoreAppCoordinator(appSupportURL: appSupportURL)
        let intake = NativeIntakeController(
            bundleIdentifier: configuration.bundleIdentifier,
            appGroupIdentifier: configuration.appGroupIdentifier
        )
        self.nativeIntakeController = intake
        super.init(nibName: nil, bundle: nil)
        intake.host = self
        let manager = InstanceViewManager(
            coordinator: coordinator,
            hostContainer: zoneBContainer,
            liveActivityManager: liveManager,
            backgroundEngine: engine,
            nativeIntakeController: intake
        )
        manager.delegate = self
        self.instanceManager = manager
        partitionManager.attach(manager: manager)
        let demo = EmbeddedDemoController(
            appVersion: configuration.appVersion,
            uiBundleManager: uiBundleManager,
            hostContainer: zoneBContainer,
            liveActivityManager: liveManager,
            nativeIntakeController: intake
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
        if !zoneBContainer.isHidden, let appearance = activeZoneBStatusBar {
            switch appearance.style {
            case .lightContent: return .lightContent
            case .darkContent: return .darkContent
            case .auto: break
            }
        }
        switch overrideUserInterfaceStyle {
        case .dark: return .lightContent
        case .light: return .darkContent
        default: return .default
        }
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        applyTheme(initialTheme)
        view.backgroundColor = Self.launchSurfaceColor
        setupZoneA()
        setupZoneBAndEscapeHatch()
        setupUIBundleBanner()
        observeKeyboard()

        networkMonitor.onConnectivityChanged = { [weak self] online in
            guard let self else { return }
            Task { @MainActor in
                if online, UIApplication.shared.applicationState == .active {
                    self.scheduleAutomaticUIBundleCheck(trigger: .foreground)
                }
                await self.instanceManager.handleConnectivityChanged(online: online)
                await self.directStoreCoordinator.handleConnectivityChanged(online: online)
            }
        }
        directStoreCoordinator.onEvent = { [weak self] event in
            self?.handleDirectStoreSessionEvent(event)
        }
        networkMonitor.onConstraintsChanged = { [weak self] constraints in
            guard let self else { return }
            self.syncHostConstraints(constraints)
            if self.awaitingInitialPathForColdLaunch, self.networkMonitor.hasReceivedInitialPath {
                self.awaitingInitialPathForColdLaunch = false
                self.scheduleAutomaticUIBundleCheck(trigger: .coldLaunch)
            }
        }
        networkMonitor.start()
        syncHostConstraints(networkMonitor.currentConstraints())
        backgroundEngine.attach(
            coordinator: coordinator,
            liveActivityManager: liveActivityManager,
            delegate: self
        )
        nativeIntakeController.sweepAndIngestPendingShares()
        Task { @MainActor [weak self] in
            guard let self else { return }
            #if DEBUG
            let openedDebugLiveHost = await self.openDebugLiveHostIfConfigured()
            if openedDebugLiveHost {
                // Defer loading Zone A while the Debug live host covers it so
                // `auto_open_last_instance` cannot race it or prompt biometrics.
                self.zoneAReloadPendingOnShow = true
            } else {
                await self.reloadZoneAForActiveBundle(force: true)
            }
            #else
            await self.reloadZoneAForActiveBundle(force: true)
            #endif
            let initialBundleStatus = await self.uiBundleManager.status()
            self.uiBundleUpdateCoordinator.recordExternalStatus(
                initialBundleStatus,
                isWebViewActive: self.demoController.isActive,
                loadedVersion: self.demoController.loadedUIVersion
            )
            if initialBundleStatus.pendingUpdateVersion != nil {
                self.emitZoneAEvent(.uiBundleUpdated(status: initialBundleStatus))
            }
            self.syncUIBundleBanner()
            await self.liveActivityManager.reconcileOnLaunch()
            _ = await self.directStoreCoordinator.restoreSavedProfilesIfPresent()
        }
    }

    override func viewSafeAreaInsetsDidChange() {
        super.viewSafeAreaInsetsDidChange()
        syncInsets()
    }

    override func viewWillTransition(to size: CGSize, with coordinator: UIViewControllerTransitionCoordinator) {
        super.viewWillTransition(to: size, with: coordinator)
        coordinator.animate(
            alongsideTransition: { [weak self] _ in
                self?.syncInsets()
            },
            completion: { [weak self] _ in
                self?.syncInsets()
            }
        )
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        view.window?.overrideUserInterfaceStyle = overrideUserInterfaceStyle
        syncHostSurfaceAppearance()
        syncInsets()
        if !networkMonitor.hasReceivedInitialPath {
            awaitingInitialPathForColdLaunch = true
        }
        scheduleAutomaticUIBundleCheck(trigger: .coldLaunch)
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
        let schemeHandler = ZoneASchemeHandler(wwwRoot: bundledZoneARootURL)
        self.zoneASchemeHandler = schemeHandler
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .default()
        config.setURLSchemeHandler(schemeHandler, forURLScheme: ImpromptuConstants.zoneAScheme)
        config.preferences.javaScriptCanOpenWindowsAutomatically = false

        let ucc = WKUserContentController()
        let weakHandler = WeakScriptMessageHandlerWithReply(delegate: self)
        ucc.addScriptMessageHandler(
            weakHandler,
            contentWorld: .page,
            name: ImpromptuConstants.zoneAHandlerName
        )
        ucc.addScriptMessageHandler(
            weakHandler,
            contentWorld: .page,
            name: ImpromptuConstants.nativeIntakeHandlerName
        )
        ucc.addUserScript(WKUserScript(
            source: NativeIntakeScripts.makeZoneABootstrapScript(),
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        ))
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
        wv.isOpaque = false
        wv.backgroundColor = Self.launchSurfaceColor
        wv.scrollView.backgroundColor = Self.launchSurfaceColor
        wv.underPageBackgroundColor = Self.launchSurfaceColor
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

        // Non-spoofable native left-edge swipe returning straight to Zone A (specs/mobile-native.md),
        // complementing Workbench's inline `Switch server` topbar action (`ImpHost.openInstanceSwitcher`)
        // without floating native chrome over topbar buttons.
        let edgePan = UIScreenEdgePanGestureRecognizer(target: self, action: #selector(handleEscapeEdgePan(_:)))
        edgePan.edges = .left
        zoneBContainer.addGestureRecognizer(edgePan)

        NSLayoutConstraint.activate([
            zoneBContainer.topAnchor.constraint(equalTo: view.topAnchor),
            zoneBContainer.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            zoneBContainer.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            zoneBContainer.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
    }

    private func setupUIBundleBanner() {
        // Quiet, non-blocking, dismissible pill shown only when a verified OTA UI bundle is
        // ready to reload (or briefly during a manual check from the Demo sheet). Anchored below
        // the Workbench topbar so it stays clear of both topbar buttons and the bottom composer.
        uiBundleBannerView.translatesAutoresizingMaskIntoConstraints = false
        uiBundleBannerView.isHidden = true
        uiBundleBannerView.alpha = 0
        uiBundleBannerView.clipsToBounds = true
        uiBundleBannerView.layer.cornerRadius = 18
        uiBundleBannerView.layer.cornerCurve = .continuous
        uiBundleBannerView.accessibilityIdentifier = "imp-ui-bundle-banner"
        syncUIBundleBannerAppearance()

        uiBundleBannerLabel.font = UIFontMetrics(forTextStyle: .footnote)
            .scaledFont(for: .systemFont(ofSize: 13, weight: .medium))
        uiBundleBannerLabel.adjustsFontForContentSizeCategory = true
        uiBundleBannerLabel.textColor = .label
        uiBundleBannerLabel.numberOfLines = 1
        uiBundleBannerLabel.lineBreakMode = .byTruncatingTail
        uiBundleBannerLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        var reloadConfig = UIButton.Configuration.borderedProminent()
        reloadConfig.title = "Reload"
        reloadConfig.buttonSize = .mini
        reloadConfig.cornerStyle = .capsule
        reloadConfig.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
        uiBundleReloadButton.configuration = reloadConfig
        uiBundleReloadButton.accessibilityLabel = "Reload UI update"
        uiBundleReloadButton.accessibilityIdentifier = "imp-ui-bundle-reload"
        uiBundleReloadButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        uiBundleReloadButton.setContentHuggingPriority(.required, for: .horizontal)
        uiBundleReloadButton.addTarget(self, action: #selector(handleUIBundleReloadTapped), for: .touchUpInside)

        var dismissConfig = UIButton.Configuration.plain()
        dismissConfig.image = UIImage(
            systemName: "xmark",
            withConfiguration: UIImage.SymbolConfiguration(pointSize: 11, weight: .semibold)
        )
        dismissConfig.baseForegroundColor = .secondaryLabel
        dismissConfig.contentInsets = NSDirectionalEdgeInsets(top: 6, leading: 6, bottom: 6, trailing: 6)
        uiBundleDismissButton.configuration = dismissConfig
        uiBundleDismissButton.accessibilityLabel = "Dismiss UI update notice"
        uiBundleDismissButton.accessibilityIdentifier = "imp-ui-bundle-dismiss"
        uiBundleDismissButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        uiBundleDismissButton.setContentHuggingPriority(.required, for: .horizontal)
        uiBundleDismissButton.addTarget(self, action: #selector(handleUIBundleDismissTapped), for: .touchUpInside)

        let stack = UIStackView(arrangedSubviews: [
            uiBundleBannerLabel,
            uiBundleReloadButton,
            uiBundleDismissButton,
        ])
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.axis = .horizontal
        stack.alignment = .center
        stack.spacing = 8
        stack.isLayoutMarginsRelativeArrangement = true
        stack.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 6, leading: 14, bottom: 6, trailing: 8)

        uiBundleBannerView.contentView.addSubview(stack)
        view.addSubview(uiBundleBannerView)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: uiBundleBannerView.contentView.topAnchor),
            stack.leadingAnchor.constraint(equalTo: uiBundleBannerView.contentView.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: uiBundleBannerView.contentView.trailingAnchor),
            stack.bottomAnchor.constraint(equalTo: uiBundleBannerView.contentView.bottomAnchor),

            uiBundleBannerView.centerXAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerXAnchor),
            uiBundleBannerView.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 56),
            uiBundleBannerView.leadingAnchor.constraint(
                greaterThanOrEqualTo: view.safeAreaLayoutGuide.leadingAnchor,
                constant: 16
            ),
            uiBundleBannerView.trailingAnchor.constraint(
                lessThanOrEqualTo: view.safeAreaLayoutGuide.trailingAnchor,
                constant: -16
            ),
            uiBundleBannerView.heightAnchor.constraint(greaterThanOrEqualToConstant: 36),
        ])
    }

    private func scheduleZoneAReloadForActiveBundle(force: Bool = false, yieldFirst: Bool = false) {
        guard isViewLoaded else { return }
        if !zoneBContainer.isHidden {
            // Defer reloading Zone A while Zone B/Demo covers it so Zone A's
            // auto_open_last_instance boot path cannot close Demo or prompt biometrics.
            zoneAReloadPendingOnShow = true
            return
        }
        Task { @MainActor [weak self] in
            if yieldFirst {
                await Task.yield()
            }
            guard let self else { return }
            if !self.zoneBContainer.isHidden {
                self.zoneAReloadPendingOnShow = true
                return
            }
            await self.reloadZoneAForActiveBundle(force: force)
        }
    }

    private func reloadZoneAForActiveBundle(force: Bool) async {
        guard isViewLoaded else { return }
        zoneAResolveGeneration &+= 1
        let resolveGen = zoneAResolveGeneration
        let resolution = await uiBundleManager.resolveZoneARoot(bundledFallback: bundledZoneARootURL)
        guard zoneAResolveGeneration == resolveGen else { return }
        if !force,
           zoneALoadedVersion != nil,
           zoneALoadedSource == resolution.source,
           zoneALoadedVersion == resolution.version,
           zoneALoadedRootURL == resolution.rootURL {
            zoneAReloadPendingOnShow = false
            return
        }
        if resolution.source == .hotReload {
            try? await uiBundleManager.beginBootAttempt(uiVersion: resolution.version, surface: .zoneA)
            guard zoneAResolveGeneration == resolveGen else { return }
        }
        loadZoneA(from: resolution)
    }

    private func loadZoneA(from resolution: ZoneARootResolution) {
        guard let url = URL(string: "capacitor://localhost/index.html") else { return }
        zoneALoadGeneration &+= 1
        let gen = zoneALoadGeneration
        zoneABootWatchdogTask?.cancel()
        zoneABootWatchdogTask = nil
        zoneAReady = false
        zoneANativeIntakeReady = false
        zoneACurrentLoadCommitted = false
        nativeIntakeController.markZoneAReset()
        zoneADidLoadRegistryForCurrentLoad = false
        zoneAEnteredAutoOpenForCurrentLoad = false
        zoneAReloadPendingOnShow = false
        zoneALoadedSource = resolution.source
        zoneALoadedVersion = resolution.version
        zoneALoadedRootURL = resolution.rootURL
        zoneASchemeHandler.updateWWWRoot(resolution.rootURL)
        zoneACurrentNavigation = zoneAWebView.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData))

        guard resolution.source == .hotReload else { return }
        let expectedVersion = resolution.version
        let timeout = ImpromptuConstants.uiBundleBootTimeoutSeconds
        zoneABootWatchdogTask = Task { @MainActor [weak self] in
            let outcome = await UIBundleBootWatchdog.awaitReady(
                timeoutSeconds: timeout,
                isActive: { UIApplication.shared.applicationState == .active },
                isCommitted: { [weak self] in
                    guard let self else { return false }
                    return self.zoneALoadGeneration == gen && self.zoneACurrentLoadCommitted
                },
                probeReady: { [weak self] in
                    guard let self, self.zoneALoadGeneration == gen else { return false }
                    return await self.probeZoneABootReady()
                }
            )
            guard let self, !Task.isCancelled, self.zoneALoadGeneration == gen else { return }
            self.zoneABootWatchdogTask = nil
            switch outcome {
            case .ready:
                if let confirmed = try? await self.uiBundleManager.confirmBootReady(
                    uiVersion: expectedVersion,
                    surface: .zoneA
                ) {
                    guard self.zoneALoadGeneration == gen else { return }
                    self.emitZoneAEvent(.uiBundleUpdated(status: confirmed))
                    self.uiBundleUpdateCoordinator.recordExternalStatus(
                        confirmed,
                        isWebViewActive: self.demoController.isActive,
                        loadedVersion: self.demoController.loadedUIVersion
                    )
                    self.syncUIBundleBanner()
                }
            case .timedOut:
                self.handleZoneABootFailure(
                    expectedVersion: expectedVersion,
                    generation: gen,
                    reason: "Zone A UI bundle '\(expectedVersion)' exceeded \(Int(timeout))s boot handshake timeout"
                )
            case .cancelled:
                return
            }
        }
    }

    private func markZoneAAutoOpenProgressIfBooting() {
        if zoneACurrentLoadCommitted, zoneADidLoadRegistryForCurrentLoad {
            zoneAEnteredAutoOpenForCurrentLoad = true
        }
    }

    private func probeZoneABootReady() async -> Bool {
        guard let webView = zoneAWebView else { return false }
        let probe = """
        const root = document.getElementById('imp-root');
        const main = root && root.querySelector('imp-shell[data-widget="zone-a.shell"] [data-slot="main"]');
        if (document.readyState === 'loading' || !root || !main || main.childElementCount === 0) {
          return 'pending';
        }
        return root.dataset.zoneAReady === '1' ? 'ready' : 'mounted';
        """
        do {
            let result = try await webView.callAsyncJavaScript(probe, arguments: [:], in: nil, contentWorld: .page)
            guard let state = result as? String else { return false }
            if state == "ready" {
                return true
            }
            // When auto_open_last_instance waits on Face ID or a slow server probe before
            // main.ts sets data-zone-a-ready="1", a mounted shell that already finished
            // registryLoad and invoked the auto-open bridge call has booted cleanly.
            return state == "mounted" && zoneAEnteredAutoOpenForCurrentLoad
        } catch {
            return false
        }
    }

    private func handleZoneABootFailure(expectedVersion: String, generation: UInt64, reason: String) {
        guard zoneALoadGeneration == generation,
              zoneALoadedSource == .hotReload,
              zoneALoadedVersion == expectedVersion else { return }
        zoneALoadGeneration &+= 1
        let recoveryGen = zoneALoadGeneration
        zoneAResolveGeneration &+= 1
        let resolveGen = zoneAResolveGeneration
        zoneABootWatchdogTask?.cancel()
        zoneABootWatchdogTask = nil
        zoneACurrentNavigation = nil
        zoneACurrentLoadCommitted = false
        zoneAReady = false
        zoneANativeIntakeReady = false
        nativeIntakeController.markZoneAReset()
        Task { @MainActor [weak self] in
            guard let self,
                  self.zoneALoadGeneration == recoveryGen,
                  self.zoneAResolveGeneration == resolveGen else { return }
            let current = await self.uiBundleManager.status()
            guard self.zoneALoadGeneration == recoveryGen,
                  self.zoneAResolveGeneration == resolveGen else { return }
            var rolledBack: UIBundleStatus?
            if current.activeSource == .hotReload, current.activeVersion == expectedVersion {
                rolledBack = try? await self.uiBundleManager.rollback(reason: reason)
                guard self.zoneALoadGeneration == recoveryGen,
                      self.zoneAResolveGeneration == resolveGen else { return }
            }
            let nextResolution = await self.uiBundleManager.resolveZoneARoot(bundledFallback: self.bundledZoneARootURL)
            guard self.zoneALoadGeneration == recoveryGen,
                  self.zoneAResolveGeneration == resolveGen else { return }
            if nextResolution.source == .hotReload, nextResolution.version == expectedVersion {
                // Fail closed straight to immutable Bundle.main/www if rollback could not
                // advance away from the failing version, so Zone A can never loop or brick.
                self.loadZoneA(from: ZoneARootResolution(
                    rootURL: self.bundledZoneARootURL,
                    source: .bundled,
                    version: current.bundledVersion
                ))
            } else {
                if nextResolution.source == .hotReload {
                    try? await self.uiBundleManager.beginBootAttempt(
                        uiVersion: nextResolution.version,
                        surface: .zoneA
                    )
                    guard self.zoneALoadGeneration == recoveryGen,
                          self.zoneAResolveGeneration == resolveGen else { return }
                }
                self.loadZoneA(from: nextResolution)
            }
            if let rolledBack {
                self.emitZoneAEvent(.uiBundleUpdated(status: rolledBack))
                if self.demoController.isActive {
                    await self.demoController.hotReloadActiveBundle(expectedVersion: rolledBack.activeVersion)
                }
                self.uiBundleUpdateCoordinator.recordExternalStatus(
                    rolledBack,
                    isWebViewActive: self.demoController.isActive,
                    loadedVersion: self.demoController.loadedUIVersion
                )
                self.syncUIBundleBanner()
            }
        }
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
            selector: #selector(handleKeyboardFrameChange(_:)),
            name: UIResponder.keyboardWillShowNotification,
            object: nil
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleKeyboardDidChangeFrame(_:)),
            name: UIResponder.keyboardDidChangeFrameNotification,
            object: nil
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleKeyboardDidChangeFrame(_:)),
            name: UIResponder.keyboardDidShowNotification,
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
            selector: #selector(handleKeyboardDidHide(_:)),
            name: UIResponder.keyboardDidHideNotification,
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
        guard let overlap = keyboardOverlap(from: notification) else { return }
        applyKeyboardEvent(.willChangeFrame(overlap: overlap))
    }

    @objc private func handleKeyboardDidChangeFrame(_ notification: Notification) {
        // Re-sync all pinned surfaces (Zone A, Zone B, and Demo) after WebKit finishes any
        // `interactive-widget=resizes-content` layout shrink or focus-reveal scroll.
        guard let overlap = keyboardOverlap(from: notification) else { return }
        applyKeyboardEvent(.didChangeFrame(overlap: overlap))
    }

    @objc private func handleKeyboardWillHide(_ notification: Notification) {
        applyKeyboardEvent(.willHide)
    }

    @objc private func handleKeyboardDidHide(_ notification: Notification) {
        // Always re-sync all surfaces on keyboardDidHide even when keyboardWillChangeFrame
        // already reported overlap == 0, because WKWebView can finish restoring visualViewport
        // or its outer scroll offset silently after the dismiss animation starts.
        applyKeyboardEvent(.didHide)
        Task { @MainActor [weak self] in
            guard let self, self.keyboardHeight == 0 else { return }
            self.resetActiveWebViewKeyboardScrollOffsets()
        }
    }

    private func keyboardOverlap(from notification: Notification) -> Double? {
        guard let frameValue = notification.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? NSValue else {
            return nil
        }
        let rawEndFrame = frameValue.cgRectValue
        let endFrame: CGRect
        if let window = view.window, let screen = window.windowScene?.screen {
            let inWindow = window.convert(rawEndFrame, from: screen.coordinateSpace)
            endFrame = view.convert(inWindow, from: window as UIView?)
        } else {
            endFrame = view.convert(rawEndFrame, from: nil)
        }
        guard !endFrame.isNull, endFrame.intersects(view.bounds) else {
            return 0
        }
        return SafeInsets.dockedKeyboardOverlap(
            viewMinY: Double(view.bounds.minY),
            viewMaxY: Double(view.bounds.maxY),
            keyboardMinY: Double(endFrame.minY),
            keyboardMaxY: Double(endFrame.maxY),
            keyboardWidth: Double(endFrame.width),
            keyboardHeight: Double(endFrame.height)
        )
    }

    private func applyKeyboardEvent(_ event: KeyboardViewportEvent) {
        let transition = SafeInsets.keyboardTransition(
            previousHeight: Double(keyboardHeight),
            event: event
        )
        keyboardHeight = CGFloat(transition.keyboardHeight)
        if transition.shouldSyncAllInsets {
            syncInsets()
        } else if transition.shouldResetScrollOffsets {
            resetActiveWebViewKeyboardScrollOffsets()
        }
    }

    private func resetActiveWebViewKeyboardScrollOffsets() {
        zoneAWebView?.resetKeyboardScrollOffsetIfUnzoomed()
        instanceManager.resetKeyboardScrollOffsetIfUnzoomed()
        demoController.resetKeyboardScrollOffsetIfUnzoomed()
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

    private func syncHostConstraints(_ constraints: HostConstraints) {
        instanceManager.updateConstraints(constraints)
        demoController.updateConstraints(constraints)
        updateZoneAConstraints(constraints)
        if zoneAReady {
            emitZoneAEvent(.hostConstraints(constraints))
        }
    }

    private func updateZoneAConstraints(_ constraints: HostConstraints) {
        guard let zoneAWebView, zoneAWebView.url != nil else { return }
        let script = """
        const root = document.documentElement;
        if (root) {
          if (lowPower) root.setAttribute('data-low-power', 'true');
          else root.removeAttribute('data-low-power');
          if (lowData) root.setAttribute('data-low-data', 'true');
          else root.removeAttribute('data-low-data');
        }
        """
        zoneAWebView.callAsyncJavaScript(
            script,
            arguments: [
                "lowData": constraints.lowData,
                "lowPower": constraints.lowPower,
            ],
            in: nil,
            in: .page
        ) { _ in }
    }

    private func updateZoneAInsets(_ insets: SafeInsets) {
        guard let zoneAWebView, zoneAWebView.url != nil else { return }
        zoneAWebView.resetKeyboardScrollOffsetIfUnzoomed()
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
        zoneAWebView.callAsyncJavaScript(
            script,
            arguments: [
                "top": insets.top,
                "right": insets.right,
                "bottom": insets.bottom,
                "left": insets.left,
                "keyboard": insets.keyboard,
                "hostHeight": Double(zoneAWebView.bounds.height),
            ],
            in: nil,
            in: .page
        ) { _ in }
    }

    /// Zone A is a pinned `100dvh` shell that scrolls exclusively inside `.imp-za-scroll`.
    /// Prevent WKWebView's programmatic input-focus pan from pushing the outer shell off-screen
    /// while leaving inner CSS scrolling, interactive keyboard dismiss, and pinch-zoom intact.
    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard let wv = zoneAWebView, scrollView === wv.scrollView, !isResettingZoneAScrollOffset else {
            return
        }
        isResettingZoneAScrollOffset = true
        defer { isResettingZoneAScrollOffset = false }
        wv.resetKeyboardScrollOffsetIfUnzoomed()
    }

    private func showZoneB() {
        zoneAWebView?.endEditing(true)
        zoneBContainer.isHidden = false
        view.bringSubviewToFront(zoneBContainer)
        zoneAWebView.isAccessibilityElement = false
        zoneAWebView.accessibilityElementsHidden = true
        syncHostSurfaceAppearance()
        if !demoController.isActive {
            dismissTransientUIBundleFeedback()
        }
        syncUIBundleBanner()
        nativeIntakeController.scheduleFlush()
    }

    private func showZoneA() {
        zoneBContainer.endEditing(true)
        cancelActiveOpen(advanceToken: true)
        let wasDemoActive = demoController.isActive
        #if DEBUG
        let wasDebugLive = demoController.debugLiveServerURL != nil
        #else
        let wasDebugLive = false
        #endif
        if wasDemoActive {
            Task { @MainActor [weak self] in
                await self?.demoController.close()
            }
        }
        instanceManager.deactivateActiveSlot()
        hideZoneBContainer()
        if wasDemoActive && !wasDebugLive {
            emitZoneAEvent(.demoExited)
        }
    }

    private func hideZoneBContainer() {
        zoneBContainer.endEditing(true)
        zoneBContainer.isHidden = true
        activeZoneBStatusBar = nil
        dismissTransientUIBundleFeedback()
        syncHostSurfaceAppearance()
        syncUIBundleBanner()
        zoneAWebView.accessibilityElementsHidden = false
        updateZoneAInsets(currentSafeInsets())
        if zoneAReloadPendingOnShow {
            scheduleZoneAReloadForActiveBundle(force: false)
        } else {
            nativeIntakeController.scheduleFlush()
        }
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
            nativeIntakeController.scheduleFlush()
        }
    }

    private func applyTheme(_ theme: ThemePreference) {
        switch theme {
        case .system: overrideUserInterfaceStyle = .unspecified
        case .light: overrideUserInterfaceStyle = .light
        case .dark: overrideUserInterfaceStyle = .dark
        }
        viewIfLoaded?.window?.overrideUserInterfaceStyle = overrideUserInterfaceStyle
        syncHostSurfaceAppearance()
    }

    private func applyZoneBStatusBar(_ appearance: StatusBarAppearance?) {
        // Keep overrideUserInterfaceStyle untouched so a `system` page theme continues
        // tracking the OS `prefers-color-scheme` while status-bar icons & surfaces match live.
        activeZoneBStatusBar = appearance
        syncHostSurfaceAppearance()
    }

    private func syncHostSurfaceAppearance() {
        guard isViewLoaded else { return }
        let surface: UIColor
        if !zoneBContainer.isHidden, let rgb = activeZoneBStatusBar?.rgb {
            surface = rgb.uiColor
        } else {
            surface = Self.launchSurfaceColor
        }
        view.backgroundColor = surface
        zoneBContainer.backgroundColor = surface
        view.window?.backgroundColor = surface
        syncUIBundleBannerAppearance()
        setNeedsStatusBarAppearanceUpdate()
    }

    // MARK: - Scene Lifecycle & Deep Links

    func handleSceneDidEnterBackground() {
        guard isViewLoaded else { return }
        // Use wall-clock ms because ProcessInfo.systemUptime pauses during iOS deep sleep.
        backgroundedAtMs = EpochClock.nowMs()
        instanceManager.handlePause()
        backgroundEngine.handleSceneDidEnterBackground(environment: networkMonitor.snapshot())
        let directStore = directStoreCoordinator
        liveActivityManager.beginBackgroundFlush {
            await directStore.handleSceneDidEnterBackground()
        }
    }

    func handleSceneDidDisconnect() {
        guard isViewLoaded else { return }
        let wasDemo = demoController.isActive
        instanceManager.handlePause()
        backgroundEngine.handleSceneDidEnterBackground(environment: networkMonitor.snapshot())
        let demo = demoController
        let directStore = directStoreCoordinator
        liveActivityManager.beginBackgroundFlush {
            await directStore.handleSceneDidDisconnect()
            if wasDemo {
                await demo?.close()
            }
        }
    }

    func handleSceneDidBecomeActive() {
        guard isViewLoaded else { return }
        // Re-sync even after resign-active without backgrounding (e.g. Control Center toggle).
        resetActiveWebViewKeyboardScrollOffsets()
        syncHostConstraints(networkMonitor.currentConstraints())
        scheduleAutomaticUIBundleCheck(trigger: .foreground)
        nativeIntakeController.sweepAndIngestPendingShares()
        nativeIntakeController.scheduleFlush()
        guard let started = backgroundedAtMs else { return }
        backgroundedAtMs = nil
        let hiddenMs = max(0, EpochClock.nowMs() - started)
        let activePairingId = instanceManager.activePairingId
        let activeInstanceId = instanceManager.activeInstanceId
        if !demoController.isActive, let activePairingId, let activeInstanceId {
            backgroundEngine.emitPendingForSlot(pairingId: activePairingId, instanceId: activeInstanceId)
        }
        let env = networkMonitor.snapshot()
        Task { @MainActor [weak self] in
            guard let self else { return }
            await self.liveActivityManager.reconcileOnLaunch()
            await self.instanceManager.handleResume(hiddenMs: hiddenMs)
            let directStore = self.directStoreCoordinator
            let bgEngine = self.backgroundEngine
            async let directResume: Void = directStore.handleSceneDidBecomeActive(hiddenMs: hiddenMs)
            async let bgResume: Void = bgEngine.handleSceneDidBecomeActive(
                activePairingId: activePairingId,
                activeInstanceId: activeInstanceId,
                environment: env
            )
            _ = await (directResume, bgResume)
        }
    }

    private func handleDirectStoreSessionEvent(_ event: DirectStoreSessionEvent) {
        switch event {
        case let .authRequired(storeId, status, _, message):
            guard presentedViewController == nil else { return }
            let alert = UIAlertController(
                title: "Sign In Required",
                message: "Store '\(storeId)' requires authentication (HTTP \(status)): \(message)",
                preferredStyle: .alert
            )
            alert.addAction(UIAlertAction(title: "OK", style: .default))
            topPresenter().present(alert, animated: true)
        case let .upgradeRequired(storeId, serverVersion):
            guard presentedViewController == nil else { return }
            let verText = serverVersion.map { " (server protocol v\($0))" } ?? ""
            let alert = UIAlertController(
                title: "Update Required",
                message: "Store '\(storeId)' requires a compatible client protocol\(verText).",
                preferredStyle: .alert
            )
            alert.addAction(UIAlertAction(title: "OK", style: .default))
            topPresenter().present(alert, animated: true)
        default:
            break
        }
    }

    @discardableResult
    func handleShortcutItem(_ shortcutItem: UIApplicationShortcutItem) -> Bool {
        nativeIntakeController.handleShortcutItemType(shortcutItem.type)
    }

    func handleShortcutAction(_ action: NativeShortcutAction) {
        nativeIntakeController.enqueueShortcut(action)
    }

    @discardableResult
    func handleIncomingURL(_ url: URL) -> Bool {
        guard let classified = IncomingImpromptuURL.classify(
            url,
            resolvedLiveActivity: liveActivityManager.resolveDeepLink(url)
        ) else {
            return false
        }
        guard isViewLoaded else {
            if pendingIncomingURLs.count >= 16 {
                pendingIncomingURLs.removeFirst()
            }
            pendingIncomingURLs.append(url)
            return true
        }
        switch classified {
        case let .openLiveActivity(liveLink):
            Task { @MainActor in
                await self.routeLiveActivityDeepLink(liveLink)
            }

        case let .shortcut(action):
            nativeIntakeController.enqueueShortcut(action)

        case let .share(id):
            nativeIntakeController.handleShareURL(id: id)

        case let .pair(rawURI):
            // Always route pairing URIs to Zone A for mandatory exact-origin confirmation (specs/mobile-native.md).
            showZoneA()
            emitZoneAEvent(.pairURI(uri: rawURI))

        case .authCallback:
            // Handled directly by ASWebAuthenticationSession.
            break
        }
        return true
    }

    private func routeLiveActivityDeepLink(_ link: LiveActivityDeepLink) async {
        let registry = (try? await coordinator.loadReconciledRegistry().registry) ?? .empty
        let activeOwner = await liveActivityManager.activeLiveOwnerInstanceId()
        let resolution = LiveActivityDeepLinkRouter.resolve(
            link,
            registry: registry,
            activePairingId: instanceManager.activePairingId,
            activeLiveOwnerInstanceId: activeOwner,
            isDemoActive: demoController.isActive
        )
        switch resolution {
        case let .navigateActiveDemo(_, route):
            showZoneB()
            demoController.deliverDeepLink(route)

        case let .openDemo(demoLink, _):
            _ = await openDemoWorkspace(initialDeepLink: demoLink)

        case let .navigateActiveInstance(pairingId, _, route):
            if await instanceManager.deliverDeepLinkIfActive(pairingId: pairingId, route: route) {
                showZoneB()
                return
            }
            await openPairedInstanceFromDeepLink(
                pairingId: pairingId,
                route: route,
                biometricLock: registry.prefs.biometricLock
            )

        case let .openInstance(instance, _, route):
            await openPairedInstanceFromDeepLink(
                pairingId: instance.pairingId,
                route: route,
                biometricLock: registry.prefs.biometricLock
            )

        case let .chooseInstance(candidates, _, route):
            presentInstanceChooser(
                candidates: candidates,
                route: route,
                biometricLock: registry.prefs.biometricLock
            )

        case .rejected:
            return
        }
    }

    private func openPairedInstanceFromDeepLink(
        pairingId: String,
        route: InstanceRoute,
        biometricLock: Bool
    ) async {
        if biometricLock {
            let unlocked = await evaluateBiometric(reason: "Unlock Impromptu to open link")
            guard unlocked else { return }
        }
        let outcome = try? await openInstance(pairingId: pairingId, mode: .auto, route: route)
        if let outcome,
           !outcome.superseded,
           let obj = outcome.reply.objectValue,
           obj["state"]?.stringValue == "fallback",
           let reason = obj["reason"]?.stringValue,
           let reg = try? await coordinator.currentRegistry() {
            showZoneA()
            emitZoneAEvent(.instanceFallback(pairingId: pairingId, reason: reason, registry: reg))
        }
    }

    private func presentInstanceChooser(
        candidates: [SavedInstance],
        route: InstanceRoute,
        biometricLock: Bool
    ) {
        let sheet = UIAlertController(
            title: "Choose Server",
            message: "Multiple saved servers match this link.",
            preferredStyle: .actionSheet
        )
        for inst in candidates {
            sheet.addAction(UIAlertAction(title: "\(inst.effectiveDisplayName) (\(inst.baseURL))", style: .default) { [weak self] _ in
                guard let self else { return }
                Task { @MainActor in
                    await self.openPairedInstanceFromDeepLink(
                        pairingId: inst.pairingId,
                        route: route,
                        biometricLock: biometricLock
                    )
                }
            })
        }
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        let host = topPresenter()
        configurePopover(sheet, sourceView: host.view)
        host.present(sheet, animated: true)
    }

    // MARK: - Native Escape Hatch (specs/mobile-native.md)

    @objc private func handleEscapeEdgePan(_ recognizer: UIScreenEdgePanGestureRecognizer) {
        guard recognizer.state == .ended else { return }
        let translation = recognizer.translation(in: view).x
        let velocity = recognizer.velocity(in: view).x
        if translation > 72 || velocity > 450 {
            showZoneA()
        }
    }

    override func accessibilityPerformEscape() -> Bool {
        guard !zoneBContainer.isHidden else { return false }
        showZoneA()
        return true
    }

    private func presentDemoEscapeSheet() {
        #if DEBUG
        if let liveURL = demoController.debugLiveServerURL {
            presentDebugLiveHostEscapeSheet(serverURL: liveURL)
            return
        }
        #endif
        Task { @MainActor [weak self] in
            guard let self,
                  self.demoController.isActive,
                  self.presentedViewController == nil else { return }
            let bundleStatus = await self.uiBundleManager.status()
            let liveStatus = await self.liveActivityManager.currentStatus()
            guard self.demoController.isActive,
                  self.presentedViewController == nil else { return }
            let pendingVersion = self.uiBundleUpdateCoordinator.pendingReloadVersion
            let displayedVersion = self.demoController.loadedUIVersion ?? bundleStatus.activeVersion
            let sourceLabel = displayedVersion == bundleStatus.bundledVersion ? "Bundled UI" : "Live UI"
            let pendingSuffix = pendingVersion.map { " · Update ready (\($0))" } ?? ""
            let islandSuffix = (liveStatus.active && liveStatus.isDemo) ? " · Dynamic Island active" : ""
            let sheet = UIAlertController(
                title: "Demo Workspace",
                message: "Offline sample SQLite Store · \(sourceLabel) \(displayedVersion)\(pendingSuffix)\(islandSuffix)",
                preferredStyle: .actionSheet
            )
            if self.liveActivityManager.isSupported {
                sheet.addAction(UIAlertAction(title: "Dynamic Island Preview…", style: .default) { [weak self] _ in
                    self?.presentDemoLiveActivityPreviewSheet()
                })
            }
            if let pendingVersion {
                sheet.addAction(UIAlertAction(title: "Update & Reload UI (\(pendingVersion))", style: .default) { [weak self] _ in
                    self?.handleUIBundleReloadTapped()
                })
            }
            sheet.addAction(UIAlertAction(title: "Reset Demo Store", style: .default) { [weak self] _ in
                guard let self else { return }
                Task { @MainActor in
                    _ = await self.demoController.reset()
                    self.syncUIBundleBanner()
                }
            })
            if !bundleStatus.pinnedToBundled {
                sheet.addAction(UIAlertAction(title: "Check for UI Update", style: .default) { [weak self] _ in
                    guard let self else { return }
                    Task { @MainActor in
                        _ = await self.performManualUIBundleCheck(manifestURL: nil, showBannerFeedback: true)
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
                            self.clearUIBundleBannerAndPendingReload()
                            self.zoneASchemeHandler?.updateWWWRoot(self.bundledZoneARootURL)
                            self.scheduleZoneAReloadForActiveBundle(force: false)
                            await self.demoController.hotReloadActiveBundle(expectedVersion: updated.activeVersion)
                        }
                    }
                }
            })
            sheet.addAction(UIAlertAction(title: "Exit Demo to Servers", style: .destructive) { [weak self] _ in
                self?.showZoneA()
            })
            sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
            self.configurePopover(sheet, sourceView: self.view)
            self.present(sheet, animated: true)
        }
    }

    private func presentDemoLiveActivityPreviewSheet() {
        guard demoController.isActive,
              liveActivityManager.isSupported,
              presentedViewController == nil else {
            return
        }
        let anchorRect = CGRect(x: view.bounds.midX, y: view.bounds.midY, width: 1, height: 1)
        let preview = liveActivityManager.makeDemoPreviewSheet(
            workspaceLabel: ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
            sourceView: view,
            sourceRect: anchorRect
        )
        present(preview, animated: true)
    }

    private func scheduleAutomaticUIBundleCheck(trigger: UIBundleUpdateTrigger) {
        guard uiBundleChannelConfig.autoCheckEnabled else { return }
        let isOnline = networkMonitor.snapshot().isSatisfied
        Task { @MainActor [weak self] in
            guard let self else { return }
            let decision = await self.uiBundleUpdateCoordinator.triggerCheck(
                trigger,
                isOnline: isOnline,
                isWebViewActive: { [weak self] in self?.demoController.isActive ?? false },
                loadedVersion: { [weak self] in self?.demoController.loadedUIVersion }
            )
            if case let .completed(result, deduplicated, _) = decision {
                if !deduplicated {
                    self.emitZoneAEvent(.uiBundleUpdated(status: result.status))
                }
                // Never force-reload a live WKWebView mid-session; surface the quiet reload pill.
                self.syncUIBundleBanner()
            }
        }
    }

    private func performManualUIBundleCheck(
        manifestURL: String?,
        showBannerFeedback: Bool
    ) async -> UIBundleCheckResult {
        if showBannerFeedback {
            uiBundleBannerHideTask?.cancel()
            uiBundleBannerHideTask = nil
            showingManualUIBundleFeedback = true
            if canShowUIBundleBanner {
                presentUIBundleBanner(
                    text: "Checking…",
                    actionTitle: nil,
                    actionAccessibilityLabel: nil
                )
            }
        }
        let decision = await uiBundleUpdateCoordinator.triggerCheck(
            .manual,
            manifestURL: manifestURL,
            isOnline: networkMonitor.snapshot().isSatisfied,
            isWebViewActive: { [weak self] in self?.demoController.isActive ?? false },
            loadedVersion: { [weak self] in self?.demoController.loadedUIVersion }
        )
        switch decision {
        case let .completed(result, deduplicated, _):
            if !deduplicated {
                emitZoneAEvent(.uiBundleUpdated(status: result.status))
            }
            if showBannerFeedback {
                scheduleTransientUIBundleBannerDismissIfNeeded()
            }
            // Never force-reload a live WKWebView mid-session; surface the quiet reload pill.
            syncUIBundleBanner()
            return result
        case .skipped:
            if showBannerFeedback {
                showingManualUIBundleFeedback = false
            }
            syncUIBundleBanner()
            return UIBundleCheckResult(outcome: .upToDate, status: await uiBundleManager.status())
        }
    }

    @objc private func handleUIBundleReloadTapped() {
        uiBundleBannerHideTask?.cancel()
        uiBundleBannerHideTask = nil
        showingManualUIBundleFeedback = false
        Task { @MainActor [weak self] in
            guard let self else { return }
            _ = try? await self.applyPendingUIBundleUpdate(
                yieldZoneAReload: false,
                showBannerFeedback: true
            )
        }
    }

    /// Re-verifies, activates, and hot-reloads a staged OTA UI bundle after explicit user opt-in
    /// (from the native Update/Reload pill, Demo escape sheet, or Zone A `uiBundle.apply`).
    @discardableResult
    private func applyPendingUIBundleUpdate(
        yieldZoneAReload: Bool,
        showBannerFeedback: Bool
    ) async throws -> UIBundleStatus {
        uiBundleBannerHideTask?.cancel()
        uiBundleBannerHideTask = nil
        showingManualUIBundleFeedback = false
        if uiBundleUpdateCoordinator.pendingReloadVersion == nil {
            let current = await uiBundleManager.status()
            uiBundleUpdateCoordinator.recordExternalStatus(
                current,
                isWebViewActive: demoController.isActive,
                loadedVersion: demoController.loadedUIVersion
            )
            if uiBundleUpdateCoordinator.pendingReloadVersion == nil {
                syncUIBundleBanner()
                return current
            }
        }
        let applied = await uiBundleUpdateCoordinator.applyPendingUpdate { activated in
            self.emitZoneAEvent(.uiBundleUpdated(status: activated))
            if !self.zoneBContainer.isHidden {
                self.zoneAReloadPendingOnShow = true
                self.syncUIBundleBanner()
                if self.demoController.isActive {
                    await self.demoController.hotReloadActiveBundle(expectedVersion: activated.activeVersion)
                }
            } else {
                if yieldZoneAReload {
                    self.scheduleZoneAReloadForActiveBundle(force: false, yieldFirst: true)
                } else {
                    await self.reloadZoneAForActiveBundle(force: false)
                }
                if self.demoController.isActive {
                    await self.demoController.hotReloadActiveBundle(expectedVersion: activated.activeVersion)
                }
                if showBannerFeedback {
                    self.showingManualUIBundleFeedback = true
                    self.scheduleTransientUIBundleBannerDismissIfNeeded()
                }
                self.syncUIBundleBanner()
            }
        }
        if let applied {
            syncUIBundleBanner()
            return applied
        }
        let current = await uiBundleManager.status()
        if case let .error(message) = uiBundleUpdateCoordinator.inlineStatus {
            emitZoneAEvent(.uiBundleUpdated(status: current))
            if showBannerFeedback {
                showingManualUIBundleFeedback = true
                scheduleTransientUIBundleBannerDismissIfNeeded()
            }
            syncUIBundleBanner()
            throw NSError(
                domain: "\(configuration.bundleIdentifier).ui-bundle",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: message]
            )
        }
        syncUIBundleBanner()
        return current
    }

    @objc private func handleUIBundleDismissTapped() {
        if showingManualUIBundleFeedback {
            dismissTransientUIBundleFeedback()
        } else {
            uiBundleBannerHideTask?.cancel()
            uiBundleBannerHideTask = nil
            uiBundleUpdateCoordinator.dismissReloadBanner()
        }
        syncUIBundleBanner()
    }

    private func dismissTransientUIBundleFeedback() {
        uiBundleBannerHideTask?.cancel()
        uiBundleBannerHideTask = nil
        showingManualUIBundleFeedback = false
        uiBundleUpdateCoordinator.dismissTransientStatus()
    }

    private func clearUIBundleBannerAndPendingReload() {
        dismissTransientUIBundleFeedback()
        uiBundleUpdateCoordinator.clearPendingReload()
        if isViewLoaded {
            setUIBundleBannerVisible(false, animated: false)
        }
    }

    private var canShowUIBundleBanner: Bool {
        #if DEBUG
        if !zoneBContainer.isHidden, demoController.debugLiveServerURL != nil {
            return false
        }
        #endif
        return zoneBContainer.isHidden || demoController.isActive
    }

    private func scheduleTransientUIBundleBannerDismissIfNeeded() {
        uiBundleBannerHideTask?.cancel()
        uiBundleBannerHideTask = nil
        let delayNs: UInt64
        switch uiBundleUpdateCoordinator.inlineStatus {
        case .upToDate, .pinned:
            delayNs = 3_500_000_000
        case .error:
            delayNs = 6_000_000_000
        case .idle, .checking, .updateReady:
            return
        }
        uiBundleBannerHideTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: delayNs)
            guard let self, !Task.isCancelled else { return }
            self.showingManualUIBundleFeedback = false
            self.uiBundleUpdateCoordinator.dismissTransientStatus()
            self.syncUIBundleBanner()
        }
    }

    private func syncUIBundleBannerAppearance() {
        let style: UIUserInterfaceStyle
        if !zoneBContainer.isHidden, let appearance = activeZoneBStatusBar {
            switch appearance.style {
            case .lightContent: style = .dark
            case .darkContent: style = .light
            case .auto: style = .unspecified
            }
        } else {
            style = .unspecified
        }
        uiBundleBannerView.overrideUserInterfaceStyle = style
        let traits = uiBundleBannerView.traitCollection
        uiBundleBannerView.layer.borderWidth = 1.0 / max(1.0, traits.displayScale)
        uiBundleBannerView.layer.borderColor = UIColor.separator.resolvedColor(with: traits).cgColor
    }

    private func syncUIBundleBanner() {
        guard isViewLoaded else { return }
        guard canShowUIBundleBanner else {
            setUIBundleBannerVisible(false, animated: false)
            return
        }
        if showingManualUIBundleFeedback {
            switch uiBundleUpdateCoordinator.inlineStatus {
            case .checking, .upToDate, .pinned, .error:
                if let text = uiBundleUpdateCoordinator.inlineStatus.displayText {
                    presentUIBundleBanner(text: text, actionTitle: nil, actionAccessibilityLabel: nil)
                    return
                }
            case .updateReady, .idle:
                showingManualUIBundleFeedback = false
            }
        }
        if let pending = uiBundleUpdateCoordinator.visibleReloadBannerVersion {
            let isLiveDemo = demoController.isActive && !zoneBContainer.isHidden
            presentUIBundleBanner(
                text: "UI update ready",
                actionTitle: isLiveDemo ? "Reload" : "Update",
                actionAccessibilityLabel: isLiveDemo
                    ? "Update and reload UI to \(pending)"
                    : "Update UI to \(pending)"
            )
        } else {
            setUIBundleBannerVisible(false, animated: true)
        }
    }

    private func presentUIBundleBanner(
        text: String,
        actionTitle: String?,
        actionAccessibilityLabel: String?
    ) {
        syncUIBundleBannerAppearance()
        uiBundleBannerLabel.text = text
        if let actionTitle {
            uiBundleReloadButton.isHidden = false
            var config = uiBundleReloadButton.configuration
            config?.title = actionTitle
            uiBundleReloadButton.configuration = config
        } else {
            uiBundleReloadButton.isHidden = true
        }
        if let actionAccessibilityLabel {
            uiBundleReloadButton.accessibilityLabel = actionAccessibilityLabel
        }
        setUIBundleBannerVisible(true, animated: true)
    }

    private func setUIBundleBannerVisible(_ visible: Bool, animated: Bool) {
        uiBundleBannerView.layer.removeAllAnimations()
        if visible {
            view.bringSubviewToFront(uiBundleBannerView)
            if uiBundleBannerView.isHidden {
                uiBundleBannerView.isHidden = false
                if animated && !UIAccessibility.isReduceMotionEnabled {
                    uiBundleBannerView.alpha = 0
                    UIView.animate(withDuration: 0.18) {
                        self.uiBundleBannerView.alpha = 1
                    }
                } else {
                    uiBundleBannerView.alpha = 1
                }
            } else {
                uiBundleBannerView.alpha = 1
            }
        } else if !uiBundleBannerView.isHidden {
            if animated && !UIAccessibility.isReduceMotionEnabled {
                UIView.animate(
                    withDuration: 0.15,
                    animations: {
                        self.uiBundleBannerView.alpha = 0
                    },
                    completion: { [weak self] finished in
                        guard let self, finished, self.uiBundleBannerView.alpha == 0 else { return }
                        self.uiBundleBannerView.isHidden = true
                    }
                )
            } else {
                uiBundleBannerView.alpha = 0
                uiBundleBannerView.isHidden = true
            }
        }
    }

    // MARK: - Zone A Bridge (impZoneA)

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        if message.name == ImpromptuConstants.nativeIntakeHandlerName {
            let frame = message.frameInfo.makeFrameContext(webViewURL: zoneAWebView.url)
            nativeIntakeController.handleMessage(
                body: message.body,
                frame: frame,
                token: NativeIntakeSurfaceToken(surface: .zoneA, generation: zoneALoadGeneration),
                pairedServer: nil,
                onReady: { [weak self] in
                    guard let self, self.zoneACurrentLoadCommitted else { return }
                    self.zoneANativeIntakeReady = true
                },
                replyHandler: replyHandler
            )
            return
        }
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
            let loadGen = zoneALoadGeneration
            let wasCommitted = zoneACurrentLoadCommitted
            let snapshot = try await coordinator.loadReconciledRegistry()
            if wasCommitted, zoneALoadGeneration == loadGen {
                zoneADidLoadRegistryForCurrentLoad = true
            }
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
            instanceManager.refreshInstanceMetadata(from: saved)
            await backgroundEngine.syncProfiles(from: saved)
            return .object(["ok": .bool(true)])

        case let .serverProbe(baseURL, timeoutMs):
            markZoneAAutoOpenProgressIfBooting()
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
            markZoneAAutoOpenProgressIfBooting()
            return try await openInstance(pairingId: pairingId, mode: mode, route: route).reply

        case let .instanceDisconnect(pairingId):
            let priorInstanceId = (try? await coordinator.currentRegistry())?
                .instance(forPairingId: pairingId)?
                .instanceId
            let result = try await coordinator.disconnect(pairingId: pairingId, attemptServerRevoke: true)
            if let priorInstanceId,
               !instanceManager.hasAnotherActiveSlot(forInstanceId: priorInstanceId, excludingPairingId: pairingId) {
                await liveActivityManager.endForDisconnect(instanceId: priorInstanceId)
            }
            await clearStalePairedHostUIBundleManifest(remaining: result.registry)
            await clearStaleDirectStoreSessions(remaining: result.registry)
            if instanceManager.activePairingId == nil {
                showZoneA()
            }
            return result.toJSONValue()

        case let .instanceSetPushMode(pairingId, mode):
            let result = await backgroundEngine.setPushMode(pairingId: pairingId, mode: mode)
            return result.toJSONValue()

        case let .instanceWipeSpacePartition(pairingId, storeId):
            await backgroundEngine.clearStagedDeltas(pairingId: pairingId, storeId: storeId)
            return .object(["wiped": .bool(true)])

        case let .authOpenSSO(baseURL, pairingId, oidc):
            let completed = await ssoController.openSSO(
                serverURL: baseURL,
                pairingId: pairingId,
                oidc: oidc,
                coordinator: coordinator
            )
            if completed, oidc, let registry = try? await coordinator.currentRegistry() {
                await backgroundEngine.syncProfiles(from: registry)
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
            markZoneAAutoOpenProgressIfBooting()
            let unlocked = await evaluateBiometric(reason: reason)
            return .object(["unlocked": .bool(unlocked)])

        case .demoOpen:
            return await openDemoWorkspace(initialDeepLink: nil)

        case .demoReset:
            let wasActive = demoController.isActive
            let reply = await demoController.reset(autoStartLiveActivity: wasActive)
            if !wasActive && reply.objectValue?["state"]?.stringValue == "opened" {
                // Keep Zone A visible when reset is triggered from Settings.
                await demoController.close()
            }
            syncUIBundleBanner()
            return reply

        case .demoExit:
            await demoController.close()
            showZoneA()
            return .object(["ok": .bool(true)])

        case .uiBundleStatus:
            return (await uiBundleManager.status()).toJSONValue()

        case let .uiBundleCheck(manifestURL):
            return (await performManualUIBundleCheck(manifestURL: manifestURL, showBannerFeedback: false)).toJSONValue()

        case .uiBundleApply:
            let updated = try await applyPendingUIBundleUpdate(
                yieldZoneAReload: true,
                showBannerFeedback: false
            )
            return updated.toJSONValue()

        case let .uiBundleSetPinned(pinned):
            let updated = try await uiBundleManager.setPinnedToBundled(pinned)
            emitZoneAEvent(.uiBundleUpdated(status: updated))
            if pinned {
                clearUIBundleBannerAndPendingReload()
                zoneASchemeHandler?.updateWWWRoot(bundledZoneARootURL)
                if demoController.isActive {
                    await demoController.hotReloadActiveBundle(expectedVersion: updated.activeVersion)
                }
                scheduleZoneAReloadForActiveBundle(force: false, yieldFirst: true)
            }
            return updated.toJSONValue()

        case .uiBundleReset:
            let updated = try await uiBundleManager.resetToBundled()
            emitZoneAEvent(.uiBundleUpdated(status: updated))
            clearUIBundleBannerAndPendingReload()
            zoneASchemeHandler?.updateWWWRoot(bundledZoneARootURL)
            if demoController.isActive {
                await demoController.hotReloadActiveBundle(expectedVersion: updated.activeVersion)
            }
            scheduleZoneAReloadForActiveBundle(force: false, yieldFirst: true)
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
        defer { clearActiveOpen(token: openToken) }
        let env = networkMonitor.snapshot()
        let priorInstanceId = (try? await coordinator.currentRegistry())?
            .instance(forPairingId: canonical)?
            .instanceId
        guard openToken == currentOpenToken else {
            return await cancelledOpenReply()
        }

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
                if (revoked || InstanceViewManager.shouldEndLiveActivity(for: reason)),
                   let priorInstanceId,
                   !instanceManager.hasAnotherActiveSlot(forInstanceId: priorInstanceId, excludingPairingId: canonical) {
                    await liveActivityManager.endForDisconnect(instanceId: priorInstanceId)
                }
                if revoked {
                    await clearStalePairedHostUIBundleManifest(remaining: registry)
                    await clearStaleDirectStoreSessions(remaining: registry)
                    await emitRegistryUpdated(registry)
                }
                return (fallbackReply(reason: reason, registry: registry), false)
            }

        case let .fallback(reason, registry, revoked):
            clearActiveOpen(token: openToken)
            showZoneA()
            if (revoked || InstanceViewManager.shouldEndLiveActivity(for: reason)),
               let priorInstanceId,
               !instanceManager.hasAnotherActiveSlot(forInstanceId: priorInstanceId, excludingPairingId: canonical) {
                await liveActivityManager.endForDisconnect(instanceId: priorInstanceId)
            }
            if revoked {
                await clearStalePairedHostUIBundleManifest(remaining: registry)
                await clearStaleDirectStoreSessions(remaining: registry)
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
                await clearStaleDirectStoreSessions(remaining: updatedRegistry)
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

    private func clearStaleDirectStoreSessions(remaining registry: InstanceRegistry) async {
        let remainingOrigins = Set(
            registry.instances.compactMap {
                try? NormalizedServerURL.parse($0.baseURL, requireExplicitScheme: true).origin
            }
        )
        await directStoreCoordinator.clearStaleStores(remainingOrigins: remainingOrigins)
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

    private func openDemoWorkspace(initialDeepLink: LiveActivityDeepLink?) async -> JSONValue {
        isOpeningDemo = true
        defer {
            isOpeningDemo = false
            nativeIntakeController.scheduleFlush()
        }
        cancelActiveOpen(advanceToken: true)
        instanceManager.deactivateActiveSlot(endLiveActivity: true)
        activeZoneBStatusBar = nil
        demoController.updateInsets(currentSafeInsets())
        demoController.updateConstraints(networkMonitor.currentConstraints())
        let reply = await demoController.open(initialDeepLink: initialDeepLink)
        if reply.objectValue?["state"]?.stringValue == "opened" {
            activeZoneBStatusBar = demoController.statusBarAppearance
            showZoneB()
            let status = await uiBundleManager.status()
            if demoController.isActive {
                uiBundleUpdateCoordinator.recordExternalStatus(
                    status,
                    isWebViewActive: true,
                    loadedVersion: demoController.loadedUIVersion
                )
                syncUIBundleBanner()
            }
        }
        return reply
    }

    #if DEBUG
    /// Opens `--live-url` / `IMP_DEV_LIVE_URL` on launch (Debug builds only).
    /// Reuses an existing paired instance when `baseURL` matches (preserving its Keychain session,
    /// APNs push, and persistent partition while honoring `biometricLock`); otherwise opens the
    /// host directly in `EmbeddedDemoController`'s isolated `.nonPersistent()` Zone B `WKWebView`.
    private func openDebugLiveHostIfConfigured() async -> Bool {
        guard let liveURL = DebugLiveHostConfig.resolve() else { return false }
        if let snapshot = try? await coordinator.loadReconciledRegistry(),
           let matched = snapshot.registry.instances.first(where: { instance in
               (try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true)) == liveURL
           }) {
            applyTheme(snapshot.registry.prefs.theme)
            if snapshot.registry.prefs.biometricLock {
                let unlocked = await evaluateBiometric(reason: "Unlock Impromptu to open live dev host")
                guard unlocked else { return false }
            }
            if let outcome = try? await openInstance(pairingId: matched.pairingId, mode: .online, route: nil),
               !outcome.superseded,
               !zoneBContainer.isHidden {
                return true
            }
            return false
        }
        isOpeningDemo = true
        defer {
            isOpeningDemo = false
            nativeIntakeController.scheduleFlush()
        }
        cancelActiveOpen(advanceToken: true)
        instanceManager.deactivateActiveSlot(endLiveActivity: true)
        activeZoneBStatusBar = nil
        demoController.updateInsets(currentSafeInsets())
        demoController.updateConstraints(networkMonitor.currentConstraints())
        guard await demoController.openDebugLiveHost(liveURL) else {
            return false
        }
        activeZoneBStatusBar = demoController.statusBarAppearance
        showZoneB()
        return true
    }

    private func presentDebugLiveHostEscapeSheet(serverURL: NormalizedServerURL) {
        guard demoController.isActive, presentedViewController == nil else { return }
        let sheet = UIAlertController(
            title: "Debug Live Host",
            message: serverURL.baseURLString,
            preferredStyle: .actionSheet
        )
        sheet.addAction(UIAlertAction(title: "Reload Live Host", style: .default) { [weak self] _ in
            self?.demoController.reloadDebugLiveHost()
        })
        if liveActivityManager.isSupported {
            sheet.addAction(UIAlertAction(title: "Dynamic Island Preview…", style: .default) { [weak self] _ in
                self?.presentDemoLiveActivityPreviewSheet()
            })
        }
        sheet.addAction(UIAlertAction(title: "Exit to Servers", style: .destructive) { [weak self] _ in
            self?.showZoneA()
        })
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        configurePopover(sheet, sourceView: view)
        present(sheet, animated: true)
    }
    #endif

    private func emitRegistryUpdated(_ registry: InstanceRegistry) async {
        instanceManager.refreshInstanceMetadata(from: registry)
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
        if let current = zoneACurrentNavigation, navigation == current {
            zoneACurrentLoadCommitted = true
        }
        updateZoneAInsets(currentSafeInsets())
        updateZoneAConstraints(networkMonitor.currentConstraints())
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let current = zoneACurrentNavigation, navigation == current else {
            return
        }
        zoneACurrentLoadCommitted = true
        zoneAReady = true
        zoneANativeIntakeReady = true
        updateZoneAInsets(currentSafeInsets())
        let constraints = networkMonitor.currentConstraints()
        updateZoneAConstraints(constraints)
        emitZoneAEvent(.hostConstraints(constraints))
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
        nativeIntakeController.scheduleFlush()
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        guard shouldTreatZoneANavigationErrorAsBootFailure(navigation: navigation, error: error),
              let expectedVersion = zoneALoadedVersion else { return }
        handleZoneABootFailure(
            expectedVersion: expectedVersion,
            generation: zoneALoadGeneration,
            reason: "Zone A provisional navigation failed: \(error.localizedDescription)"
        )
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        guard shouldTreatZoneANavigationErrorAsBootFailure(navigation: navigation, error: error),
              let expectedVersion = zoneALoadedVersion else { return }
        handleZoneABootFailure(
            expectedVersion: expectedVersion,
            generation: zoneALoadGeneration,
            reason: "Zone A navigation failed: \(error.localizedDescription)"
        )
    }

    private func shouldTreatZoneANavigationErrorAsBootFailure(navigation: WKNavigation?, error: Error) -> Bool {
        guard zoneALoadedSource == .hotReload, zoneABootWatchdogTask != nil else {
            return false
        }
        let nsError = error as NSError
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled {
            return false
        }
        guard let current = zoneACurrentNavigation, let navigation, navigation == current else {
            return false
        }
        return true
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        zoneAReady = false
        zoneANativeIntakeReady = false
        zoneACurrentLoadCommitted = false
        nativeIntakeController.markZoneAReset()
        if zoneALoadedSource == .hotReload,
           zoneABootWatchdogTask != nil,
           let expectedVersion = zoneALoadedVersion {
            handleZoneABootFailure(
                expectedVersion: expectedVersion,
                generation: zoneALoadGeneration,
                reason: "Zone A WebContent process terminated during UI boot"
            )
        } else {
            zoneALoadedVersion = nil
            scheduleZoneAReloadForActiveBundle(force: true)
        }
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

    func webView(
        _ webView: WKWebView,
        requestMediaCapturePermissionFor origin: WKSecurityOrigin,
        initiatedByFrame frame: WKFrameInfo,
        type: WKMediaCaptureType,
        decisionHandler: @escaping (WKPermissionDecision) -> Void
    ) {
        let ctx = frame.makeFrameContext(webViewURL: webView.url)
        if type == .microphone, (try? FrameGuard.verifyZoneA(ctx)) != nil {
            decisionHandler(.prompt)
        } else {
            decisionHandler(.deny)
        }
    }

    // MARK: - NativeIntakeHost

    func nativeIntakeActiveTarget() -> NativeIntakeTarget? {
        guard isViewLoaded else { return nil }
        if !zoneBContainer.isHidden {
            if demoController.isActive {
                return demoController.nativeIntakeTarget()
            }
            return instanceManager.activeNativeIntakeTarget()
        }
        // Hold pending actions while a Zone B or Demo transition is in flight so
        // they land directly in the opening Workbench (or flush to Zone A on fallback).
        guard activeOpen == nil, !isOpeningDemo else { return nil }
        guard zoneAReady || zoneANativeIntakeReady,
              zoneACurrentLoadCommitted,
              let url = zoneAWebView.url,
              FrameGuard.allowsZoneAMainFrameNavigation(to: url) else {
            return nil
        }
        return NativeIntakeTarget(
            token: NativeIntakeSurfaceToken(surface: .zoneA, generation: zoneALoadGeneration),
            webView: zoneAWebView,
            isURLAllowed: { url in
                guard let url else { return false }
                return FrameGuard.allowsZoneAMainFrameNavigation(to: url)
            }
        )
    }

    func nativeIntakeZoneAWebView(forGeneration generation: UInt64) -> WKWebView? {
        guard isViewLoaded,
              zoneALoadGeneration == generation,
              zoneACurrentLoadCommitted,
              let url = zoneAWebView.url,
              FrameGuard.allowsZoneAMainFrameNavigation(to: url) else {
            return nil
        }
        return zoneAWebView
    }

    // MARK: - EmbeddedDemoControllerDelegate

    func embeddedDemoDidRequestExternalURL(_ url: URL) {
        guard let safe = NormalizedServerURL.validateExternalURL(url.absoluteString) else { return }
        Task { @MainActor [weak self] in
            _ = await self?.presentExternalURL(safe)
        }
    }

    func embeddedDemoOpenExternal(_ url: URL) async -> Bool {
        guard let safe = NormalizedServerURL.validateExternalURL(url.absoluteString) else { return false }
        return await presentExternalURL(safe)
    }

    func embeddedDemoShareOut(title: String?, text: String?, url: URL?) async -> Bool {
        await shareOut(title: title, text: text, url: url)
    }

    func embeddedDemoTriggerHaptic(_ kind: HapticKind) {
        triggerNativeHaptic(kind)
    }

    func embeddedDemoDidUpdateStatusBar(_ appearance: StatusBarAppearance) {
        guard demoController.isActive, !zoneBContainer.isHidden else { return }
        applyZoneBStatusBar(appearance)
    }

    func embeddedDemoDidRequestSwitcher() {
        presentDemoEscapeSheet()
    }

    func embeddedDemoDidUpdateUIBundle(_ status: UIBundleStatus) {
        if status.activeSource == .bundled, zoneALoadedSource == .hotReload {
            zoneASchemeHandler?.updateWWWRoot(bundledZoneARootURL)
            scheduleZoneAReloadForActiveBundle(force: false)
        } else if status.activeSource == .hotReload, status.activeVersion != zoneALoadedVersion {
            scheduleZoneAReloadForActiveBundle(force: false)
        }
        emitZoneAEvent(.uiBundleUpdated(status: status))
        uiBundleUpdateCoordinator.recordExternalStatus(
            status,
            isWebViewActive: demoController.isActive,
            loadedVersion: demoController.loadedUIVersion
        )
        syncUIBundleBanner()
    }

    // MARK: - InstanceViewManagerDelegate

    func instanceViewManager(_ manager: InstanceViewManager, openExternal url: URL) async -> Bool {
        await presentExternalURL(url)
    }

    func instanceViewManager(_ manager: InstanceViewManager, shareOutTitle title: String?, text: String?, url: URL?) async -> Bool {
        await shareOut(title: title, text: text, url: url)
    }

    func instanceViewManager(_ manager: InstanceViewManager, triggerHaptic kind: HapticKind) {
        triggerNativeHaptic(kind)
    }

    func instanceViewManager(_ manager: InstanceViewManager, didUpdateStatusBar appearance: StatusBarAppearance?) {
        guard !demoController.isActive else { return }
        applyZoneBStatusBar(appearance)
    }

    private func shareOut(title: String?, text: String?, url: URL?) async -> Bool {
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

    private func triggerNativeHaptic(_ kind: HapticKind) {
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
            nativeIntakeController.revokeSurface(.normalizedZoneB(key))
            Task { @MainActor in
                await clearStalePairedHostUIBundleManifest(remaining: registry)
                await clearStaleDirectStoreSessions(remaining: registry)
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
        nativeIntakeController.revokeSurface(.normalizedZoneB(pairingId))
        showZoneA()
        Task { @MainActor in
            await clearStalePairedHostUIBundleManifest(remaining: result.registry)
            await clearStaleDirectStoreSessions(remaining: result.registry)
            await emitRegistryUpdated(result.registry)
        }
    }

    func instanceViewManagerCurrentEnvironment(_ manager: InstanceViewManager) -> NetworkEnvironment {
        networkMonitor.snapshot()
    }

    func instanceViewManagerCurrentInsets(_ manager: InstanceViewManager) -> SafeInsets {
        currentSafeInsets()
    }

    // MARK: - BackgroundEngineHostDelegate

    func backgroundEngine(_ engine: BackgroundEngineController, didStageDelta delta: StagedDeltaRecord, forPairingId pairingId: String) {
        guard !demoController.isActive else { return }
        instanceManager.emitStagedDelta(delta, forPairingId: pairingId)
    }

    func backgroundEngine(_ engine: BackgroundEngineController, didSettleOutboxReceipts receipts: [BackgroundOutboxReceipt], forPairingId pairingId: String) {
        guard !demoController.isActive else { return }
        instanceManager.emitOutboxReceipts(receipts, forPairingId: pairingId)
    }

    func backgroundEngine(_ engine: BackgroundEngineController, didUpdateRegistry registry: InstanceRegistry) {
        Task { @MainActor [weak self] in
            await self?.emitRegistryUpdated(registry)
        }
    }

    func backgroundEngine(_ engine: BackgroundEngineController, didReceiveDeepLink deepLink: NotificationDeepLink) {
        Task { @MainActor [weak self] in
            guard let self,
                  let registry = try? await self.coordinator.currentRegistry(),
                  let target = deepLink.resolve(in: registry) else {
                return
            }
            await self.openPairedInstanceFromDeepLink(
                pairingId: target.pairingId,
                route: deepLink.route,
                biometricLock: registry.prefs.biometricLock
            )
        }
    }

    func backgroundEngine(_ engine: BackgroundEngineController, didDetectRevocation pairingId: String) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            let priorInstanceId = (try? await self.coordinator.currentRegistry())?
                .instance(forPairingId: pairingId)?
                .instanceId
            guard let result = try? await self.coordinator.disconnect(pairingId: pairingId, attemptServerRevoke: false) else {
                return
            }
            if let priorInstanceId,
               !self.instanceManager.hasAnotherActiveSlot(forInstanceId: priorInstanceId, excludingPairingId: pairingId) {
                await self.liveActivityManager.endForDisconnect(instanceId: priorInstanceId)
            }
            await self.clearStalePairedHostUIBundleManifest(remaining: result.registry)
            await self.clearStaleDirectStoreSessions(remaining: result.registry)
            await self.emitRegistryUpdated(result.registry)
            if self.instanceManager.activePairingId == nil && !self.demoController.isActive {
                self.showZoneA()
            }
        }
    }

    func backgroundEngine(_ engine: BackgroundEngineController, didUpdateUIBundle status: UIBundleStatus) {
        emitZoneAEvent(.uiBundleUpdated(status: status))
        uiBundleUpdateCoordinator.recordExternalStatus(
            status,
            isWebViewActive: demoController.isActive,
            loadedVersion: demoController.loadedUIVersion
        )
        syncUIBundleBanner()
    }

    func backgroundEngineCurrentEnvironment(_ engine: BackgroundEngineController) -> NetworkEnvironment {
        networkMonitor.snapshot()
    }

    func backgroundEngineIsDemoActive(_ engine: BackgroundEngineController) -> Bool {
        demoController.isActive
    }

    // MARK: - Native Modals & System Helpers

    private func presentQRScanner() async -> String? {
        guard presentedViewController == nil else { return nil }
        view.endEditing(true)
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
        view.endEditing(true)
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
            popover.permittedArrowDirections = []
        }
    }
}

extension WKWebView {
    /// Clears WKWebView outer keyboard-pan offset on a pinned shell while leaving intentional
    /// user pinch-zoom and WebKit-managed `contentInset` untouched. Runs without UIView
    /// animations and removes any in-flight `bounds.origin` animation so WebKit's animated
    /// focus-reveal scroll cannot slide the pinned shell off-screen.
    func resetKeyboardScrollOffsetIfUnzoomed() {
        let isZooming = scrollView.isZooming
        let isZoomBouncing = scrollView.isZoomBouncing
        let zoomScale = Double(scrollView.zoomScale)
        if SafeInsets.shouldPinOuterScrollOffset(
            isZooming: isZooming,
            isZoomBouncing: isZoomBouncing,
            zoomScale: zoomScale,
            offsetX: Double(scrollView.contentOffset.x),
            offsetY: Double(scrollView.contentOffset.y)
        ) {
            UIView.performWithoutAnimation {
                scrollView.setContentOffset(.zero, animated: false)
            }
        }
        if !isZooming,
           !isZoomBouncing,
           zoomScale.isFinite,
           zoomScale <= 1.01,
           scrollView.layer.animation(forKey: "bounds.origin") != nil {
            scrollView.layer.removeAnimation(forKey: "bounds.origin")
        }
    }
}

extension StatusBarRGB {
    var uiColor: UIColor {
        UIColor(
            red: CGFloat(red) / 255.0,
            green: CGFloat(green) / 255.0,
            blue: CGFloat(blue) / 255.0,
            alpha: 1.0
        )
    }
}
