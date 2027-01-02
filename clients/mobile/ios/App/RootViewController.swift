import Foundation
import ImpromptuIOSCore
import LocalAuthentication
import SafariServices
import UIKit
import WebKit

/// Root container hosting the trusted bundled Zone A shell (`capacitor://localhost`),
/// the isolated Zone B `InstanceViewManager`, and the always-reachable native escape hatch.
@MainActor
final class RootViewController: UIViewController, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandlerWithReply, UIGestureRecognizerDelegate, InstanceViewManagerDelegate, BackgroundEngineHostDelegate, NativeIntakeHost {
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
    let zoneBContainer = UIView()
    private(set) var zoneBEscapePan: UIPanGestureRecognizer?
    private let uiBundleBannerView = UIView(frame: .zero)
    private let uiBundleBannerLabel = UILabel()
    private let uiBundleReloadButton = UIButton(type: .system)
    private let uiBundleDismissButton = UIButton(type: .system)
    private lazy var ssoController = SSOAuthController(presenter: self)
    private let zoneAScrollPinner = PinnedWebViewScrollDelegate()
    private var downloadCoordinator: WebViewDownloadCoordinator!
    private(set) var instanceManager: InstanceViewManager!
    private let bundledZoneARootURL = Bundle.main.resourceURL?
        .appendingPathComponent(ImpromptuConstants.bundledZoneADirectory, isDirectory: true)
        .standardizedFileURL
    private var zoneASchemeHandler: ZoneASchemeHandler!
    private(set) var zoneAWebView: WKWebView!
    private var zoneAReady = false
    private var zoneANativeIntakeReady = false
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
    private var zoneAPendingSwitcherOpen = false
    private var zoneACurrentLoadOpensSwitcher = false
    private(set) var pendingZoneAEvents: [ZoneANativeEvent] = []
    private var pendingIncomingURLs: [URL] = []
    private struct ActiveOpen {
        let token: UInt64
        let pairingId: String
        let generation: UInt64?
        let probeTask: Task<OptimisticOpenOutcome, Error>?
    }

    /// Zone A's Servers view shown inside the active Zone B page (`switcher.embed_v1`).
    private struct SwitcherEmbed {
        let pairingId: String
        var spec: SwitcherFrameSpec
        /// Latest usable frame, in the hosting web view's coordinates.
        var frame: SwitcherEmbedPolicy.Frame
        var insets: UIEdgeInsets
        var isFullscreen = false
    }

    @MainActor
    private struct ZoneAEdgeConstraints {
        let top: NSLayoutConstraint
        let leading: NSLayoutConstraint
        let trailing: NSLayoutConstraint
        let bottom: NSLayoutConstraint

        var all: [NSLayoutConstraint] { [top, leading, trailing, bottom] }

        func apply(_ insets: UIEdgeInsets) {
            top.constant = insets.top
            leading.constant = insets.left
            trailing.constant = -insets.right
            bottom.constant = -insets.bottom
        }
    }

    private var switcherEmbed: SwitcherEmbed?
    private var zoneAEdges: ZoneAEdgeConstraints?
    private var switcherGuardTask: Task<Void, Never>?
    var isSwitcherEmbedded: Bool { switcherEmbed != nil }
    var isSwitcherEmbedFullscreen: Bool { switcherEmbed?.isFullscreen ?? false }
    private var zoneATheme: ThemePreference
    private var activeZoneBStatusBar: StatusBarAppearance?
    private var backgroundedAtMs: Int64?
    private var lastMemoryWarningUptime: TimeInterval?
    private var currentOpenToken: UInt64 = 0
    private var activeOpen: ActiveOpen?
    private(set) var resumablePairingId: String?
    private var awaitingInitialPathForColdLaunch = false
    private var showingManualUIBundleFeedback = false
    private var uiBundleBannerHideTask: Task<Void, Never>?
    private var dismissedServerSkewKeys: Set<String> = []

    init(
        configuration: AppConfiguration,
        liveActivityManager: LiveActivityManager? = nil,
        backgroundEngine: BackgroundEngineController? = nil,
        uiBundleManager: UIBundleManager? = nil,
        uiBundleChannelConfig: UIBundleChannelConfig? = nil,
        credentialStore: (any CredentialStore)? = nil,
        registryStore: (any RegistryStore)? = nil
    ) {
        let engine = backgroundEngine ?? .shared
        let liveManager = liveActivityManager ?? .shared
        self.configuration = configuration
        self.backgroundEngine = engine
        self.liveActivityManager = liveManager
        let partitionManager = WebKitPartitionManager()
        let credentialStore = credentialStore ?? engine.credentialStore
        let registryStore = registryStore ?? engine.registryStore
        self.zoneATheme = (try? registryStore.load().prefs.theme) ?? RegistryPrefs().theme
        let apiClient = engine.apiClient
        self.coordinator = PairingCoordinator(
            apiClient: apiClient,
            credentialStore: credentialStore,
            registryStore: registryStore,
            partitionManager: partitionManager
        )
        let appSupportURL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory.appendingPathComponent("impromptu-support", isDirectory: true)
        let resolvedChannelConfig = uiBundleChannelConfig ?? engine.uiBundleChannelConfig
        let resolvedBundleManager = uiBundleManager ?? engine.uiBundleManager
        self.uiBundleChannelConfig = resolvedChannelConfig
        self.uiBundleManager = resolvedBundleManager
        self.uiBundleUpdateCoordinator = UIBundleUpdateCoordinator(
            manager: resolvedBundleManager,
            channelConfig: resolvedChannelConfig
        )
        self.directStoreCoordinator = DirectStoreAppCoordinator(appSupportURL: appSupportURL)
        let intake = NativeIntakeController(
            bundleIdentifier: configuration.bundleIdentifier,
            appGroupIdentifier: configuration.appGroupIdentifier
        )
        self.nativeIntakeController = intake
        super.init(nibName: nil, bundle: nil)
        intake.host = self
        let downloads = WebViewDownloadCoordinator { [weak self] fileURL in
            _ = await self?.presentShareSheet(items: [fileURL])
        }
        self.downloadCoordinator = downloads
        let manager = InstanceViewManager(
            coordinator: coordinator,
            hostContainer: zoneBContainer,
            liveActivityManager: liveManager,
            backgroundEngine: engine,
            nativeIntakeController: intake,
            downloadCoordinator: downloads
        )
        manager.delegate = self
        self.instanceManager = manager
        partitionManager.attach(manager: manager)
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
        switch HostAppearancePolicy.resolvedStatusBarStyle(
            isZoneBVisible: !zoneBContainer.isHidden,
            zoneBAppearance: activeZoneBStatusBar,
            zoneATheme: zoneATheme
        ) {
        case .lightContent: return .lightContent
        case .darkContent: return .darkContent
        case .auto: return .default
        }
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        overrideUserInterfaceStyle = HostAppearancePolicy.windowThemeOverride.uiUserInterfaceStyle
        view.backgroundColor = Self.launchSurfaceColor
        setupZoneA()
        setupZoneBAndEscapeHatch()
        setupUIBundleBanner()
        applyTheme(zoneATheme)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) {
            (self: RootViewController, _: UITraitCollection) in
            self.syncHostSurfaceAppearance()
        }
        observeMemoryWarnings()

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
                isWebViewActive: false,
                loadedVersion: nil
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
        instanceManager.resetKeyboardScrollOffsetIfUnzoomed()
    }

    override func viewWillTransition(to size: CGSize, with coordinator: UIViewControllerTransitionCoordinator) {
        super.viewWillTransition(to: size, with: coordinator)
        coordinator.animate(
            alongsideTransition: { [weak self] _ in
                self?.instanceManager.resetKeyboardScrollOffsetIfUnzoomed()
            },
            completion: { [weak self] _ in
                self?.instanceManager.resetKeyboardScrollOffsetIfUnzoomed()
            }
        )
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        view.window?.overrideUserInterfaceStyle = HostAppearancePolicy.windowThemeOverride.uiUserInterfaceStyle
        syncHostSurfaceAppearance()
        instanceManager.resetKeyboardScrollOffsetIfUnzoomed()
        if !networkMonitor.hasReceivedInitialPath {
            awaitingInitialPathForColdLaunch = true
        }
        scheduleAutomaticUIBundleCheck(trigger: .coldLaunch)
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        // Keys typed into the embedded Servers view must not count as activation of the server page.
        if !zoneBContainer.isHidden, switcherEmbed == nil, presses.contains(where: { $0.key != nil }) {
            instanceManager.recordActiveUserActivation()
        }
        super.pressesBegan(presses, with: event)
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
        let config = WebViewShell.makeConfiguration(
            dataStore: .default(),
            userContentController: ucc
        )
        config.setURLSchemeHandler(schemeHandler, forURLScheme: ImpromptuConstants.zoneAScheme)

        let wv = WebViewShell.makeWebView(
            configuration: config,
            surfaceColor: Self.launchSurfaceColor,
            navigationDelegate: self,
            uiDelegate: self,
            scrollPinner: zoneAScrollPinner
        )
        wv.overrideUserInterfaceStyle = zoneATheme.uiUserInterfaceStyle
        let backEdgePan = UIScreenEdgePanGestureRecognizer(target: self, action: #selector(handleZoneABackEdgePan(_:)))
        backEdgePan.edges = .left
        wv.addGestureRecognizer(backEdgePan)
        self.zoneAWebView = wv

        view.addSubview(wv)
        let edges = ZoneAEdgeConstraints(
            top: wv.topAnchor.constraint(equalTo: view.topAnchor),
            leading: wv.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            trailing: wv.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            bottom: wv.bottomAnchor.constraint(equalTo: view.bottomAnchor)
        )
        NSLayoutConstraint.activate(edges.all)
        zoneAEdges = edges
    }

    private func setupZoneBAndEscapeHatch() {
        zoneBContainer.translatesAutoresizingMaskIntoConstraints = false
        zoneBContainer.overrideUserInterfaceStyle = HostAppearancePolicy.windowThemeOverride.uiUserInterfaceStyle
        zoneBContainer.backgroundColor = Self.launchSurfaceColor
        zoneBContainer.isHidden = true
        view.addSubview(zoneBContainer)

        // Non-spoofable native two-finger left-edge swipe returning straight to Zone A
        // (specs/mobile-native.md), complementing Workbench's `Servers` navigation view
        // (`ImpHost.openInstanceSwitcher`) without floating native chrome or hijacking
        // single-finger left-edge swipe-back inside Zone B's WKWebView (even at root).
        let escapePan = UIPanGestureRecognizer(target: self, action: #selector(handleEscapeEdgePan(_:)))
        escapePan.minimumNumberOfTouches = 2
        escapePan.maximumNumberOfTouches = 2
        escapePan.delaysTouchesBegan = false
        escapePan.delegate = self
        zoneBContainer.addGestureRecognizer(escapePan)
        self.zoneBEscapePan = escapePan

        NSLayoutConstraint.activate([
            zoneBContainer.topAnchor.constraint(equalTo: view.topAnchor),
            zoneBContainer.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            zoneBContainer.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            zoneBContainer.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
    }

    private func setupUIBundleBanner() {
        // Quiet, non-blocking, dismissible opaque toast shown only when a verified OTA UI bundle
        // is ready to apply (or when a paired server is outdated). Styled to match `<imp-toast>`
        // (`--imp-surface-1` LaunchBackground, `--imp-radius-lg` 12pt, `--imp-border-width` 1pt,
        // `--imp-radius-sm` 6pt bordered action button) and anchored below the Workbench topbar.
        uiBundleBannerView.translatesAutoresizingMaskIntoConstraints = false
        uiBundleBannerView.isHidden = true
        uiBundleBannerView.alpha = 0
        uiBundleBannerView.isOpaque = true
        uiBundleBannerView.layer.cornerRadius = 12
        uiBundleBannerView.layer.cornerCurve = .continuous
        uiBundleBannerView.layer.shadowColor = UIColor.black.cgColor
        uiBundleBannerView.layer.shadowOffset = CGSize(width: 0, height: 6)
        uiBundleBannerView.layer.shadowRadius = 14
        uiBundleBannerView.accessibilityIdentifier = "imp-ui-bundle-banner"
        syncUIBundleBannerAppearance()

        uiBundleBannerLabel.font = UIFontMetrics(forTextStyle: .footnote)
            .scaledFont(for: .systemFont(ofSize: 13, weight: .medium))
        uiBundleBannerLabel.adjustsFontForContentSizeCategory = true
        uiBundleBannerLabel.textColor = .label
        uiBundleBannerLabel.numberOfLines = 1
        uiBundleBannerLabel.lineBreakMode = .byTruncatingTail
        uiBundleBannerLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        var reloadConfig = UIButton.Configuration.bordered()
        reloadConfig.title = "Reload"
        reloadConfig.buttonSize = .mini
        reloadConfig.cornerStyle = .fixed
        reloadConfig.baseForegroundColor = .label
        reloadConfig.background.cornerRadius = 6
        reloadConfig.background.strokeWidth = 1
        reloadConfig.background.strokeColor = .separator
        reloadConfig.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 8, bottom: 4, trailing: 8)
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
        stack.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 8, leading: 12, bottom: 8, trailing: 8)

        uiBundleBannerView.addSubview(stack)
        view.addSubview(uiBundleBannerView)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: uiBundleBannerView.topAnchor),
            stack.leadingAnchor.constraint(equalTo: uiBundleBannerView.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: uiBundleBannerView.trailingAnchor),
            stack.bottomAnchor.constraint(equalTo: uiBundleBannerView.bottomAnchor),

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
            // Defer reloading Zone A while Zone B covers it so Zone A's
            // auto_open_last_instance boot path cannot interrupt Zone B or prompt biometrics.
            clearSwitcherEmbed(notifyHost: true)
            zoneAReloadPendingOnShow = true
            return
        }
        Task { @MainActor [weak self] in
            if yieldFirst {
                await Task.yield()
            }
            guard let self else { return }
            if !self.zoneBContainer.isHidden {
                self.clearSwitcherEmbed(notifyHost: true)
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
            if zoneAPendingSwitcherOpen {
                zoneAPendingSwitcherOpen = false
                emitZoneAEvent(.switcherOpened(activePairingId: resumablePairingId))
            }
            return
        }
        if resolution.source == .hotReload {
            try? await uiBundleManager.beginBootAttempt(uiVersion: resolution.version, surface: .zoneA)
            guard zoneAResolveGeneration == resolveGen else { return }
        }
        let openSwitcher = zoneAPendingSwitcherOpen || (zoneBContainer.isHidden && resumablePairingId != nil)
        loadZoneA(from: resolution, openSwitcher: openSwitcher)
    }

    private func removePendingSwitcherOpenedEvents() {
        pendingZoneAEvents.removeAll {
            if case .switcherOpened = $0 { return true }
            return false
        }
    }

    private func loadZoneA(from resolution: ZoneARootResolution, openSwitcher: Bool = false) {
        let urlString = openSwitcher
            ? "capacitor://localhost/index.html?view=switcher"
            : "capacitor://localhost/index.html"
        guard let url = URL(string: urlString) else { return }
        clearSwitcherEmbed(notifyHost: true)
        zoneALoadGeneration &+= 1
        let gen = zoneALoadGeneration
        zoneABootWatchdogTask?.cancel()
        zoneABootWatchdogTask = nil
        zoneAReady = false
        zoneANativeIntakeReady = false
        zoneACurrentLoadCommitted = false
        zoneACurrentLoadOpensSwitcher = openSwitcher
        nativeIntakeController.markZoneAReset()
        zoneADidLoadRegistryForCurrentLoad = false
        zoneAEnteredAutoOpenForCurrentLoad = false
        zoneAReloadPendingOnShow = false
        if openSwitcher {
            zoneAPendingSwitcherOpen = false
            removePendingSwitcherOpenedEvents()
            pendingZoneAEvents.append(.switcherOpened(activePairingId: resumablePairingId))
        }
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
                        isWebViewActive: false,
                        loadedVersion: nil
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
        clearSwitcherEmbed(notifyHost: true)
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
        let preserveSwitcher = zoneACurrentLoadOpensSwitcher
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
                self.loadZoneA(
                    from: ZoneARootResolution(
                        rootURL: self.bundledZoneARootURL,
                        source: .bundled,
                        version: current.bundledVersion
                    ),
                    openSwitcher: preserveSwitcher && self.zoneBContainer.isHidden
                )
            } else {
                if nextResolution.source == .hotReload {
                    try? await self.uiBundleManager.beginBootAttempt(
                        uiVersion: nextResolution.version,
                        surface: .zoneA
                    )
                    guard self.zoneALoadGeneration == recoveryGen,
                          self.zoneAResolveGeneration == resolveGen else { return }
                }
                self.loadZoneA(
                    from: nextResolution,
                    openSwitcher: preserveSwitcher && self.zoneBContainer.isHidden
                )
            }
            if let rolledBack {
                self.emitZoneAEvent(.uiBundleUpdated(status: rolledBack))
                self.uiBundleUpdateCoordinator.recordExternalStatus(
                    rolledBack,
                    isWebViewActive: false,
                    loadedVersion: nil
                )
                self.syncUIBundleBanner()
            }
        }
    }

    private func observeMemoryWarnings() {
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleMemoryWarningNotification(_:)),
            name: UIApplication.didReceiveMemoryWarningNotification,
            object: nil
        )
    }

    private func resetActiveWebViewKeyboardScrollOffsets() {
        zoneAWebView?.resetKeyboardScrollOffsetIfUnzoomed()
        instanceManager.resetKeyboardScrollOffsetIfUnzoomed()
    }

    private func syncHostConstraints(_ constraints: HostConstraints) {
        instanceManager.updateConstraints(constraints)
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

    // MARK: - Embedded Servers view (`switcher.embed_v1`)

    /// Shows or moves Zone A over the active Zone B page. Returns `false` when refused, so the page
    /// can fall back to the full-screen switcher.
    private func applySwitcherFrame(_ spec: SwitcherFrameSpec, from pairingId: String, sourceView: UIView) -> Bool {
        guard spec.visible else {
            // The page closed it, so it needs no `switcherDismissed`.
            clearSwitcherEmbed(notifyHost: false)
            return true
        }
        guard isViewLoaded, !zoneBContainer.isHidden, zoneAReady, !zoneAReloadPendingOnShow else { return false }
        let key = pairingId.lowercased()
        let prior = switcherEmbed
        if let prior {
            guard prior.pairingId == key else { return false }
        } else {
            guard activeOpen == nil, presentedViewController == nil else { return false }
        }
        let container = sourceView.bounds
        guard let frame = SwitcherEmbedPolicy.resolvedFrame(
            for: spec,
            containerWidth: Double(container.width),
            containerHeight: Double(container.height)
        ) else {
            // An embed that is already showing keeps its last usable frame.
            return false
        }
        let rect = sourceView.convert(
            CGRect(x: frame.x, y: frame.y, width: frame.width, height: frame.height),
            to: view
        )
        let insets = UIEdgeInsets(
            top: max(0, rect.minY),
            left: max(0, rect.minX),
            bottom: max(0, view.bounds.height - rect.maxY),
            right: max(0, view.bounds.width - rect.maxX)
        )
        var next = prior ?? SwitcherEmbed(pairingId: key, spec: spec, frame: frame, insets: insets)
        next.spec = spec
        next.frame = frame
        next.insets = insets
        switcherEmbed = next

        if prior == nil {
            zoneBContainer.endEditing(true)
            view.insertSubview(zoneAWebView, aboveSubview: zoneBContainer)
            zoneAWebView.accessibilityElementsHidden = false
        }
        // In full screen only remember the frame; it is applied when the dialog closes.
        if !next.isFullscreen {
            if SwitcherEmbedPolicy.needsInteractionGuard(from: prior?.frame, to: frame) {
                guardSwitcherInteraction()
            }
            layoutZoneA(insets)
        }
        let lookChanged = prior?.spec.theme != spec.theme
            || prior?.spec.scheme != spec.scheme
            || prior?.spec.backgroundColor != spec.backgroundColor
        if prior == nil || lookChanged {
            syncZoneAInterfaceStyle()
            syncHostSurfaceAppearance()
            emitZoneAEvent(.switcherPresentation(
                embedded: true,
                activePairingId: key,
                theme: spec.theme,
                scheme: spec.scheme,
                backgroundColor: spec.backgroundColor
            ))
        }
        if prior == nil {
            UIAccessibility.post(notification: .layoutChanged, argument: zoneAWebView)
        }
        return true
    }

    /// Restores Zone A's normal full-window layout behind Zone B. Safe to call when not embedded.
    private func clearSwitcherEmbed(notifyHost: Bool) {
        guard let embed = switcherEmbed else { return }
        switcherEmbed = nil
        switcherGuardTask?.cancel()
        switcherGuardTask = nil
        zoneAWebView.isUserInteractionEnabled = true
        zoneAWebView.endEditing(true)
        view.insertSubview(zoneAWebView, belowSubview: zoneBContainer)
        layoutZoneA(.zero)
        zoneBContainer.accessibilityElementsHidden = false
        zoneAWebView.accessibilityElementsHidden = !zoneBContainer.isHidden
        syncZoneAInterfaceStyle()
        syncHostSurfaceAppearance()
        if zoneAReady {
            emitZoneAEvent(.switcherPresentation(
                embedded: false,
                activePairingId: nil,
                theme: nil,
                scheme: nil,
                backgroundColor: nil
            ))
        }
        if notifyHost {
            instanceManager.emitSwitcherDismissed(toPairingId: embed.pairingId)
        }
        if !zoneBContainer.isHidden {
            UIAccessibility.post(notification: .layoutChanged, argument: zoneBContainer)
        }
    }

    /// Expands the embed to the whole window while Zone A shows a dialog, menu, or sheet.
    private func setSwitcherFullscreen(_ fullscreen: Bool) {
        guard var embed = switcherEmbed, embed.isFullscreen != fullscreen else { return }
        embed.isFullscreen = fullscreen
        switcherEmbed = embed
        zoneBContainer.accessibilityElementsHidden = fullscreen
        layoutZoneA(fullscreen ? .zero : embed.insets)
    }

    private func layoutZoneA(_ insets: UIEdgeInsets) {
        zoneAEdges?.apply(insets)
        UIView.performWithoutAnimation {
            view.layoutIfNeeded()
        }
    }

    private func guardSwitcherInteraction() {
        switcherGuardTask?.cancel()
        zoneAWebView.isUserInteractionEnabled = false
        switcherGuardTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(SwitcherEmbedPolicy.interactionGuardSeconds * 1_000_000_000))
            guard let self, !Task.isCancelled else { return }
            self.switcherGuardTask = nil
            self.zoneAWebView.isUserInteractionEnabled = true
        }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        // Edge insets survive rotation; close the embed if the window became too small for them.
        guard let embed = switcherEmbed, !embed.isFullscreen else { return }
        let size = view.bounds.inset(by: embed.insets).size
        if !SwitcherEmbedPolicy.isUsable(width: Double(size.width), height: Double(size.height)) {
            Task { @MainActor [weak self] in
                guard let self, let current = self.switcherEmbed, !current.isFullscreen else { return }
                let size = self.view.bounds.inset(by: current.insets).size
                if !SwitcherEmbedPolicy.isUsable(width: Double(size.width), height: Double(size.height)) {
                    self.clearSwitcherEmbed(notifyHost: true)
                }
            }
        }
    }

    private func syncZoneAInterfaceStyle() {
        let style: UIUserInterfaceStyle
        switch switcherEmbed?.spec.scheme {
        case "dark": style = .dark
        case "light": style = .light
        default: style = zoneATheme.uiUserInterfaceStyle
        }
        zoneAWebView?.overrideUserInterfaceStyle = style
    }

    func showZoneB() {
        clearSwitcherEmbed(notifyHost: true)
        resumablePairingId = nil
        zoneAPendingSwitcherOpen = false
        removePendingSwitcherOpenedEvents()
        zoneAWebView?.endEditing(true)
        zoneBContainer.isHidden = false
        view.bringSubviewToFront(zoneBContainer)
        zoneAWebView.isAccessibilityElement = false
        zoneAWebView.accessibilityElementsHidden = true
        instanceManager.resetKeyboardScrollOffsetIfUnzoomed()
        syncHostSurfaceAppearance()
        dismissTransientUIBundleFeedback()
        syncUIBundleBanner()
        nativeIntakeController.scheduleFlush()
    }

    func showZoneA(allowResume: Bool = false) {
        clearSwitcherEmbed(notifyHost: true)
        zoneBContainer.endEditing(true)
        let candidate = allowResume ? instanceManager.activePairingId : nil
        cancelActiveOpen(advanceToken: true)
        resumablePairingId = candidate.flatMap {
            instanceManager.canResumeWarmSlot(pairingId: $0) ? $0.lowercased() : nil
        }
        instanceManager.deactivateActiveSlot()
        let willReloadZoneA = zoneAReloadPendingOnShow
        zoneAPendingSwitcherOpen = allowResume && willReloadZoneA
        if !allowResume {
            removePendingSwitcherOpenedEvents()
        }
        hideZoneBContainer()
        if allowResume && !willReloadZoneA {
            emitZoneAEvent(.switcherOpened(activePairingId: resumablePairingId))
        }
    }

    private func hideZoneBContainer() {
        clearSwitcherEmbed(notifyHost: true)
        zoneBContainer.endEditing(true)
        zoneBContainer.isHidden = true
        activeZoneBStatusBar = nil
        dismissTransientUIBundleFeedback()
        syncHostSurfaceAppearance()
        syncUIBundleBanner()
        zoneAWebView.accessibilityElementsHidden = false
        zoneAWebView?.resetKeyboardScrollOffsetIfUnzoomed()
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
        // Scope Zone A's theme strictly to `zoneAWebView` so `window`, `RootViewController`,
        // and `zoneBContainer` stay `.unspecified` and Zone B `system` tracks OS appearance.
        zoneATheme = theme
        overrideUserInterfaceStyle = HostAppearancePolicy.windowThemeOverride.uiUserInterfaceStyle
        viewIfLoaded?.window?.overrideUserInterfaceStyle = HostAppearancePolicy.windowThemeOverride.uiUserInterfaceStyle
        zoneBContainer.overrideUserInterfaceStyle = HostAppearancePolicy.windowThemeOverride.uiUserInterfaceStyle
        zoneAWebView?.overrideUserInterfaceStyle = theme.uiUserInterfaceStyle
        // An embedded Servers view follows its host page's scheme instead.
        syncZoneAInterfaceStyle()
        syncHostSurfaceAppearance()
    }

    private func applyZoneBStatusBar(_ appearance: StatusBarAppearance?) {
        // Keep overrideUserInterfaceStyle unspecified so a `system` page theme continues
        // tracking the OS `prefers-color-scheme` while status-bar icons & surfaces match live.
        activeZoneBStatusBar = appearance
        syncHostSurfaceAppearance()
    }

    private func syncHostSurfaceAppearance() {
        guard isViewLoaded else { return }
        let zoneAStyle = zoneATheme.uiUserInterfaceStyle
        let zoneASurface = zoneAStyle == .unspecified
            ? Self.launchSurfaceColor
            : Self.launchSurfaceColor.resolvedColor(with: UITraitCollection(userInterfaceStyle: zoneAStyle))
        if let zoneAWebView {
            WebViewShell.applySurfaceColor(switcherEmbed?.spec.rgb?.uiColor ?? zoneASurface, to: zoneAWebView)
        }
        let zoneBSurface = activeZoneBStatusBar?.rgb?.uiColor ?? Self.launchSurfaceColor
        zoneBContainer.backgroundColor = zoneBSurface
        let activeSurface = zoneBContainer.isHidden ? zoneASurface : zoneBSurface
        view.backgroundColor = activeSurface
        view.window?.backgroundColor = zoneBContainer.isHidden ? Self.launchSurfaceColor : zoneBSurface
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
        downloadCoordinator.cancelAll()
        #if DEBUG
        instanceManager.closeDebugLiveHost()
        #endif
        instanceManager.handlePause()
        backgroundEngine.handleSceneDidEnterBackground(environment: networkMonitor.snapshot())
        let directStore = directStoreCoordinator
        liveActivityManager.beginBackgroundFlush {
            await directStore.handleSceneDidDisconnect()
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
        if !instanceManager.hasActiveEphemeralHost, let activePairingId, let activeInstanceId {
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

        case let .openStore(route):
            Task { @MainActor in
                await self.routeStoreDeepLink(route)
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
            isDemoActive: false
        )
        switch resolution {
        case .navigateActiveDemo, .openDemo:
            return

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

    private func routeStoreDeepLink(_ route: InstanceRoute) async {
        let registry = (try? await coordinator.loadReconciledRegistry().registry) ?? .empty
        let resolution = LiveActivityDeepLinkRouter.resolveStoreRoute(
            route,
            registry: registry,
            activePairingId: instanceManager.activePairingId
        )
        switch resolution {
        case let .navigateActiveInstance(pairingId, resolvedRoute):
            if await instanceManager.deliverDeepLinkIfActive(pairingId: pairingId, route: resolvedRoute) {
                showZoneB()
                return
            }
            await openPairedInstanceFromDeepLink(
                pairingId: pairingId,
                route: resolvedRoute,
                biometricLock: registry.prefs.biometricLock
            )
        case let .openInstance(instance, resolvedRoute):
            await openPairedInstanceFromDeepLink(
                pairingId: instance.pairingId,
                route: resolvedRoute,
                biometricLock: registry.prefs.biometricLock
            )
        case let .chooseInstance(candidates, resolvedRoute):
            presentInstanceChooser(
                candidates: candidates,
                route: resolvedRoute,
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

    static let escapeEdgeWidth: CGFloat = 44

    static func shouldBeginZoneBEscapePan(touchStartXs: [CGFloat], velocity: CGPoint) -> Bool {
        guard touchStartXs.count == 2 else { return false }
        guard velocity.x > 0, velocity.x > abs(velocity.y) else { return false }
        return touchStartXs.allSatisfy { $0 <= escapeEdgeWidth }
    }

    func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        guard gestureRecognizer === zoneBEscapePan,
              let pan = gestureRecognizer as? UIPanGestureRecognizer else {
            return true
        }
        let count = pan.numberOfTouches
        guard count == 2 else { return false }
        let translationX = pan.translation(in: view).x
        let startXs = (0..<count).map { pan.location(ofTouch: $0, in: view).x - translationX }
        return Self.shouldBeginZoneBEscapePan(touchStartXs: startXs, velocity: pan.velocity(in: view))
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldBeRequiredToFailBy otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        false
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        gestureRecognizer === zoneBEscapePan
    }

    @objc func handleEscapeEdgePan(_ recognizer: UIPanGestureRecognizer) {
        guard recognizer.state == .ended else { return }
        let translation = recognizer.translation(in: view).x
        let velocity = recognizer.velocity(in: view).x
        if translation > 72 || velocity > 450 {
            showZoneA(allowResume: true)
        }
    }

    @objc private func handleZoneABackEdgePan(_ recognizer: UIScreenEdgePanGestureRecognizer) {
        guard recognizer.state == .ended, zoneBContainer.isHidden || isSwitcherEmbedded else { return }
        let translation = recognizer.translation(in: view).x
        let velocity = recognizer.velocity(in: view).x
        if translation > 72 || velocity > 450 {
            Task { @MainActor [weak self] in
                await self?.resumeActiveWorkspaceFromZoneA()
            }
        }
    }

    /// Steps back inside Zone A, then returns to the active workspace (closing the embed if shown).
    private func resumeActiveWorkspaceFromZoneA() async {
        guard zoneBContainer.isHidden || isSwitcherEmbedded,
              activeOpen == nil,
              let webView = zoneAWebView else {
            return
        }
        let probe = """
        const root = document.getElementById('imp-root');
        if (!root) return 'none';
        if (document.querySelector('imp-dialog[open], imp-confirm-gate[open], imp-menu[open], imp-sheet[open], imp-drawer[open], imp-popover[open], imp-select[open]')) return 'none';
        if (root.dataset.zoneAView === 'switcher') return 'switcher';
        const back = document.querySelector('[data-testid="header-back"]:not([disabled])');
        if (back) { back.click(); return 'subview'; }
        return 'none';
        """
        guard let action = (try? await webView.callAsyncJavaScript(probe, arguments: [:], in: nil, contentWorld: .page)) as? String,
              action == "switcher",
              activeOpen == nil else {
            return
        }
        if isSwitcherEmbedded {
            clearSwitcherEmbed(notifyHost: true)
            return
        }
        guard zoneBContainer.isHidden else { return }
        if let pairingId = resumablePairingId,
           instanceManager.canResumeWarmSlot(pairingId: pairingId),
           let registry = await coordinator.canResumeWarm(pairingId: pairingId),
           !registry.prefs.biometricLock,
           zoneBContainer.isHidden,
           activeOpen == nil,
           resumablePairingId == pairingId,
           instanceManager.resumeWarmSlot(pairingId: pairingId) != nil {
            showZoneB()
            return
        }
        guard zoneBContainer.isHidden, activeOpen == nil else { return }
        // Route through Zone A's Back button when biometricLock is enabled (so Face ID cannot be
        // bypassed after a mid-session toggle) or when the warm slot was evicted under memory pressure.
        let clickBack = """
        const btn = document.querySelector('[data-testid="switcher-back-btn"]:not([disabled])');
        if (btn) btn.click();
        """
        _ = try? await webView.callAsyncJavaScript(clickBack, arguments: [:], in: nil, contentWorld: .page)
    }

    override func accessibilityPerformEscape() -> Bool {
        if isSwitcherEmbedded {
            Task { @MainActor [weak self] in
                await self?.resumeActiveWorkspaceFromZoneA()
            }
            return true
        }
        if !zoneBContainer.isHidden {
            if instanceManager.goBackInActiveSlot() {
                return true
            }
            showZoneA(allowResume: true)
            return true
        }
        if resumablePairingId != nil {
            Task { @MainActor [weak self] in
                await self?.resumeActiveWorkspaceFromZoneA()
            }
            return true
        }
        return false
    }

    #if DEBUG
    private func presentDemoLiveActivityPreviewSheet() {
        guard instanceManager.debugLiveServerURL != nil,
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
    #endif

    private func scheduleAutomaticUIBundleCheck(trigger: UIBundleUpdateTrigger) {
        guard uiBundleChannelConfig.autoCheckEnabled else { return }
        let isOnline = networkMonitor.snapshot().isSatisfied
        Task { @MainActor [weak self] in
            guard let self else { return }
            let decision = await self.uiBundleUpdateCoordinator.triggerCheck(
                trigger,
                isOnline: isOnline,
                isWebViewActive: { false },
                loadedVersion: { nil }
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

    private func performManualUIBundleCheck() async -> UIBundleCheckResult {
        let decision = await uiBundleUpdateCoordinator.triggerCheck(
            .manual,
            isOnline: networkMonitor.snapshot().isSatisfied,
            isWebViewActive: { false },
            loadedVersion: { nil }
        )
        switch decision {
        case let .completed(result, deduplicated, _):
            if !deduplicated {
                emitZoneAEvent(.uiBundleUpdated(status: result.status))
            }
            // Never force-reload a live WKWebView mid-session; surface the quiet reload toast.
            syncUIBundleBanner()
            return result
        case .skipped:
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
    /// (from the native Update pill or Zone A `uiBundle.apply`).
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
                isWebViewActive: false,
                loadedVersion: nil
            )
            if uiBundleUpdateCoordinator.pendingReloadVersion == nil {
                syncUIBundleBanner()
                return current
            }
        }
        let applied = await uiBundleUpdateCoordinator.applyPendingUpdate { activated in
            self.emitZoneAEvent(.uiBundleUpdated(status: activated))
            if !self.zoneBContainer.isHidden {
                self.clearSwitcherEmbed(notifyHost: true)
                self.zoneAReloadPendingOnShow = true
                self.syncUIBundleBanner()
            } else {
                if yieldZoneAReload {
                    self.scheduleZoneAReloadForActiveBundle(force: false, yieldFirst: true)
                } else {
                    await self.reloadZoneAForActiveBundle(force: false)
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
        if !canShowUIBundleBanner, let skew = activeServerSkewBanner {
            dismissedServerSkewKeys.insert(skew.key)
        } else if showingManualUIBundleFeedback {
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
        zoneBContainer.isHidden
    }

    static func serverSkewBanner(
        isZoneBVisible: Bool,
        pairingId: String?,
        serverVersion: String?,
        dismissedKeys: Set<String>
    ) -> (key: String, text: String)? {
        guard isZoneBVisible,
              let pairingId, !pairingId.isEmpty,
              let serverVersion,
              let text = ProtocolCompatibility.outdatedServerNotice(serverVersion: serverVersion) else {
            return nil
        }
        let key = "\(pairingId.lowercased())|\(serverVersion.trimmingCharacters(in: .whitespacesAndNewlines))"
        guard !dismissedKeys.contains(key) else { return nil }
        return (key, text)
    }

    private var activeServerSkewBanner: (key: String, text: String)? {
        Self.serverSkewBanner(
            isZoneBVisible: !zoneBContainer.isHidden,
            pairingId: instanceManager.activePairingId,
            serverVersion: instanceManager.activeServerVersion,
            dismissedKeys: dismissedServerSkewKeys
        )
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
        let style = HostAppearancePolicy.resolvedBannerTheme(
            isZoneBVisible: !zoneBContainer.isHidden,
            zoneBAppearance: activeZoneBStatusBar,
            zoneATheme: zoneATheme
        ).uiUserInterfaceStyle
        uiBundleBannerView.overrideUserInterfaceStyle = style
        let traits = uiBundleBannerView.traitCollection
        uiBundleBannerView.backgroundColor = WebViewShell.launchSurfaceColor.resolvedColor(with: traits)
        uiBundleBannerView.layer.borderWidth = 1
        uiBundleBannerView.layer.borderColor = UIColor.separator.resolvedColor(with: traits).cgColor
        uiBundleBannerView.layer.shadowOpacity = traits.userInterfaceStyle == .dark ? 0.36 : 0.14
    }

    private func syncUIBundleBanner() {
        guard isViewLoaded else { return }
        guard canShowUIBundleBanner else {
            if let skew = activeServerSkewBanner {
                uiBundleDismissButton.accessibilityLabel = "Dismiss outdated server notice"
                presentUIBundleBanner(text: skew.text, actionTitle: nil, actionAccessibilityLabel: nil)
            } else {
                setUIBundleBannerVisible(false, animated: false)
            }
            return
        }
        uiBundleDismissButton.accessibilityLabel = "Dismiss UI update notice"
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
            presentUIBundleBanner(
                text: "UI update ready",
                actionTitle: "Update",
                actionAccessibilityLabel: "Update UI to \(pending)"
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

        case let .switcherSetFullscreen(fullscreen):
            setSwitcherFullscreen(fullscreen)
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
            await clearStaleDirectStoreSessions(remaining: result.registry)
            if resumablePairingId == pairingId.lowercased() {
                resumablePairingId = nil
            }
            if activeOpen?.pairingId == pairingId.lowercased() {
                cancelActiveOpen(advanceToken: true)
            }
            if instanceManager.activePairingId == nil, !zoneBContainer.isHidden {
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

        case .uiBundleStatus:
            return (await uiBundleManager.status()).toJSONValue()

        case .uiBundleCheck:
            return (await performManualUIBundleCheck()).toJSONValue()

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
                scheduleZoneAReloadForActiveBundle(force: false, yieldFirst: true)
            }
            return updated.toJSONValue()

        case .uiBundleReset:
            let updated = try await uiBundleManager.resetToBundled()
            emitZoneAEvent(.uiBundleUpdated(status: updated))
            clearUIBundleBannerAndPendingReload()
            zoneASchemeHandler?.updateWWWRoot(bundledZoneARootURL)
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
        if mode == .auto,
           route == nil,
           resumablePairingId == canonical,
           instanceManager.canResumeWarmSlot(pairingId: canonical),
           let registry = await coordinator.canResumeWarm(pairingId: canonical) {
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
            if resumablePairingId == canonical,
               let resumed = instanceManager.resumeWarmSlot(pairingId: canonical) {
                clearActiveOpen(token: openToken)
                showZoneB()
                let state = resumed == .online ? "opened_online" : "opened_offline"
                return (openedReply(state: state, registry: registry), false)
            }
        }
        // Choosing the server that is already open behind the embedded list just closes the list.
        if route == nil,
           switcherEmbed?.pairingId == canonical,
           instanceManager.activePairingId == canonical,
           instanceManager.canResumeWarmSlot(pairingId: canonical),
           let registry = await coordinator.canResumeWarm(pairingId: canonical) {
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
            if instanceManager.activePairingId == canonical,
               let loaded = instanceManager.warmResumeMode(pairingId: canonical) {
                clearActiveOpen(token: openToken)
                clearSwitcherEmbed(notifyHost: true)
                let state = loaded == .online ? "opened_online" : "opened_offline"
                return (openedReply(state: state, registry: registry), false)
            }
        }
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
        case let .promoteOnline(updatedInstance, srv, entryURL, session, promotion, needsRewarm, updatedRegistry):
            if case .stale = promotion {
                return await cancelledOpenReply()
            }
            guard openToken == currentOpenToken else {
                return await cancelledOpenReply()
            }
            if Self.shouldReloadOnlineForOptimisticPromotion(promotion, needsRewarm: needsRewarm) {
                // Server reported a newer ui_version or assetManifestHash: drop the stale
                // cached/warm shell and load the live PWA immediately to prevent version skew.
                instanceManager.cancelOptimisticBoot(pairingId: updatedInstance.pairingId, generation: generation)
                await coordinator.cancelOptimisticOpen(pairingId: updatedInstance.pairingId, generation: generation)
                await instanceManager.openOnline(
                    instance: updatedInstance,
                    serverURL: srv,
                    entryURL: entryURL,
                    session: session,
                    route: route,
                    forceReload: true,
                    isCurrent: { [weak self] in self?.currentOpenToken == openToken }
                )
                guard openToken == currentOpenToken else {
                    return await cancelledOpenReply()
                }
                clearActiveOpen(token: openToken)
                showZoneB()
                return (openedReply(state: "opened_online", registry: updatedRegistry), false)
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
                await clearStaleDirectStoreSessions(remaining: updatedRegistry)
                await emitRegistryUpdated(updatedRegistry)
            }
            return (fallbackReply(reason: reason, registry: updatedRegistry), false)

        case .cancelled:
            return await cancelledOpenReply()
        }
    }

    static func shouldReloadOnlineForOptimisticPromotion(
        _ promotion: OptimisticPromotionTransition,
        needsRewarm: Bool
    ) -> Bool {
        promotion != .stale && needsRewarm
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
                bufferedRoutes: bufferedRoutes,
                uiVersion: instance.handshake.uiVersion,
                serverVersion: instance.handshake.serverVersion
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

    #if DEBUG
    /// Opens `--live-url` / `IMP_DEV_LIVE_URL` on launch (Debug builds only).
    /// Reuses an existing paired instance when `baseURL` matches (preserving its Keychain session,
    /// APNs push, and persistent partition while honoring `biometricLock`); otherwise opens the
    /// host directly in `InstanceViewManager`'s isolated `.nonPersistent()` Zone B slot.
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
        cancelActiveOpen(advanceToken: true)
        activeZoneBStatusBar = nil
        guard instanceManager.openDebugLiveHost(liveURL) else {
            return false
        }
        activeZoneBStatusBar = instanceManager.debugLiveStatusBarAppearance
        showZoneB()
        return true
    }

    private func presentDebugLiveHostEscapeSheet(serverURL: NormalizedServerURL) {
        guard instanceManager.debugLiveServerURL != nil, presentedViewController == nil else { return }
        let sheet = UIAlertController(
            title: "Debug Live Host",
            message: serverURL.baseURLString,
            preferredStyle: .actionSheet
        )
        sheet.addAction(UIAlertAction(title: "Reload Live Host", style: .default) { [weak self] _ in
            self?.instanceManager.reloadDebugLiveHost()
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

    func emitRegistryUpdated(_ registry: InstanceRegistry) async {
        instanceManager.refreshInstanceMetadata(from: registry)
        // Never synthesize `[]` on a transient Keychain error (e.g. errSecInteractionNotAllowed):
        // doing so marks every paired server `Re-pair required` and hides the Servers Back button.
        guard let credIds = try? await coordinator.listCredentialPairingIds() else { return }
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
        if navigationAction.shouldPerformDownload {
            let sourceCtx = navigationAction.sourceFrame.makeFrameContext(webViewURL: webView.url)
            if WebDownloadPolicy.allowsZoneADownload(url: url, sourceFrame: sourceCtx) {
                decisionHandler(.download)
            } else {
                decisionHandler(.cancel)
            }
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

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void
    ) {
        let policy = WebViewShell.responsePolicy(for: navigationResponse) { url in
            WebDownloadPolicy.allowsZoneADownloadURL(url)
        }
        decisionHandler(policy)
    }

    func webView(
        _ webView: WKWebView,
        navigationAction: WKNavigationAction,
        didBecome download: WKDownload
    ) {
        downloadCoordinator.attach(download, from: webView, scope: .zoneA)
    }

    func webView(
        _ webView: WKWebView,
        navigationResponse: WKNavigationResponse,
        didBecome download: WKDownload
    ) {
        downloadCoordinator.attach(download, from: webView, scope: .zoneA)
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        if let current = zoneACurrentNavigation, navigation == current {
            zoneACurrentLoadCommitted = true
        }
        zoneAWebView?.resetKeyboardScrollOffsetIfUnzoomed()
        updateZoneAConstraints(networkMonitor.currentConstraints())
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let current = zoneACurrentNavigation, navigation == current else {
            return
        }
        zoneACurrentLoadCommitted = true
        zoneAReady = true
        zoneANativeIntakeReady = true
        zoneAWebView?.resetKeyboardScrollOffsetIfUnzoomed()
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
        clearSwitcherEmbed(notifyHost: true)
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
            return instanceManager.activeNativeIntakeTarget()
        }
        // Hold pending actions while a Zone B transition is in flight so
        // they land directly in the opening Workbench (or flush to Zone A on fallback).
        guard activeOpen == nil else { return nil }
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

    // MARK: - InstanceViewManagerDelegate

    func instanceViewManager(_ manager: InstanceViewManager, openExternal url: URL) async -> Bool {
        await presentExternalURL(url)
    }

    func instanceViewManager(_ manager: InstanceViewManager, didUpdateStatusBar appearance: StatusBarAppearance?) {
        applyZoneBStatusBar(appearance)
    }

    func instanceViewManagerDidRequestSwitcher(_ manager: InstanceViewManager) {
        #if DEBUG
        if let liveURL = manager.debugLiveServerURL {
            presentDebugLiveHostEscapeSheet(serverURL: liveURL)
            return
        }
        #endif
        showZoneA(allowResume: true)
    }

    func instanceViewManager(
        _ manager: InstanceViewManager,
        setSwitcherFrame spec: SwitcherFrameSpec,
        from pairingId: String,
        sourceView: UIView
    ) -> Bool {
        applySwitcherFrame(spec, from: pairingId, sourceView: sourceView)
    }

    func instanceViewManager(
        _ manager: InstanceViewManager,
        performSwitcherAction action: SwitcherHostAction,
        from pairingId: String
    ) -> Bool {
        guard switcherEmbed?.pairingId == pairingId.lowercased() else { return false }
        emitZoneAEvent(.switcherAction(action: action.rawValue))
        return true
    }

    func instanceViewManager(_ manager: InstanceViewManager, didLosePageFor pairingId: String) {
        if switcherEmbed?.pairingId == pairingId.lowercased() {
            clearSwitcherEmbed(notifyHost: false)
        }
    }

    func instanceViewManager(_ manager: InstanceViewManager, didDetachActiveSlot pairingId: String) {
        if resumablePairingId == pairingId.lowercased() {
            resumablePairingId = nil
        }
        // Hide Zone B immediately when a wipe detaches the active WKWebView without cancelling
        // the in-flight probe task that is finishing the wipe and reporting its typed abort.
        if manager.activePairingId == nil && !manager.hasActiveEphemeralHost {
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
        if resumablePairingId == key {
            resumablePairingId = nil
        }
        let isForeground = !manager.hasActiveEphemeralHost
            && (manager.activePairingId == nil || manager.activePairingId == key)
            && (activeOpen == nil || activeOpen?.pairingId == key)
        if revoked {
            nativeIntakeController.revokeSurface(.normalizedZoneB(key))
            Task { @MainActor in
                await clearStaleDirectStoreSessions(remaining: registry)
                await emitRegistryUpdated(registry)
            }
        }
        guard isForeground else { return }
        if !zoneBContainer.isHidden {
            showZoneA()
        } else if activeOpen?.pairingId == key {
            cancelActiveOpen(advanceToken: true)
        }
        emitZoneAEvent(.instanceFallback(pairingId: pairingId, reason: reason.wireValue, registry: registry))
    }

    func instanceViewManager(_ manager: InstanceViewManager, didUpdateRegistry registry: InstanceRegistry) {
        syncUIBundleBanner()
        Task { @MainActor in
            await emitRegistryUpdated(registry)
        }
    }

    func instanceViewManager(_ manager: InstanceViewManager, didSignOut pairingId: String, result: DisconnectResult) {
        nativeIntakeController.revokeSurface(.normalizedZoneB(pairingId))
        showZoneA()
        Task { @MainActor in
            await clearStaleDirectStoreSessions(remaining: result.registry)
            await emitRegistryUpdated(result.registry)
        }
    }

    func instanceViewManagerCurrentEnvironment(_ manager: InstanceViewManager) -> NetworkEnvironment {
        networkMonitor.snapshot()
    }

    // MARK: - BackgroundEngineHostDelegate

    func backgroundEngine(_ engine: BackgroundEngineController, didStageDelta delta: StagedDeltaRecord, forPairingId pairingId: String) {
        guard !instanceManager.hasActiveEphemeralHost else { return }
        instanceManager.emitStagedDelta(delta, forPairingId: pairingId)
    }

    func backgroundEngine(_ engine: BackgroundEngineController, didSettleOutboxReceipts receipts: [BackgroundOutboxReceipt], forPairingId pairingId: String) {
        guard !instanceManager.hasActiveEphemeralHost else { return }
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
            await self.clearStaleDirectStoreSessions(remaining: result.registry)
            await self.emitRegistryUpdated(result.registry)
            let key = pairingId.lowercased()
            if self.resumablePairingId == key {
                self.resumablePairingId = nil
            }
            if !self.zoneBContainer.isHidden
                && self.instanceManager.activePairingId == nil
                && !self.instanceManager.hasActiveEphemeralHost {
                self.showZoneA()
            } else if self.activeOpen?.pairingId == key {
                self.cancelActiveOpen(advanceToken: true)
            }
        }
    }

    func backgroundEngine(_ engine: BackgroundEngineController, didUpdateUIBundle status: UIBundleStatus) {
        guard uiBundleManager === engine.uiBundleManager else { return }
        emitZoneAEvent(.uiBundleUpdated(status: status))
        uiBundleUpdateCoordinator.recordExternalStatus(
            status,
            isWebViewActive: false,
            loadedVersion: nil
        )
        syncUIBundleBanner()
    }

    func backgroundEngineCurrentEnvironment(_ engine: BackgroundEngineController) -> NetworkEnvironment {
        networkMonitor.snapshot()
    }

    func backgroundEngineIsDemoActive(_ engine: BackgroundEngineController) -> Bool {
        instanceManager.hasActiveEphemeralHost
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
        guard let disposition = ImpromptuURI.classifyExternalURL(url) else {
            return false
        }
        switch disposition {
        case let .routeToZoneAPairing(rawURI):
            // Hand single-use Cloud Mode B `/?pair=<token>` links to Zone A for mandatory
            // exact-origin confirmation instead of auto-burning them in SFSafariViewController.
            showZoneA()
            emitZoneAEvent(.pairURI(uri: rawURI))
            return true
        case let .openInSystemBrowser(safe):
            return await UIApplication.shared.open(safe)
        case let .openInSafariViewController(safe):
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
    }

    private func presentShareSheet(items: [Any]) async -> Bool {
        let host = topPresenter()
        guard host.viewIfLoaded?.window != nil,
              !host.isBeingPresented,
              !host.isBeingDismissed else {
            return false
        }
        return await withCheckedContinuation { continuation in
            var resumed = false
            let activity = UIActivityViewController(activityItems: items, applicationActivities: nil)
            activity.completionWithItemsHandler = { _, completed, _, _ in
                guard !resumed else { return }
                resumed = true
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
        WebViewShell.configurePopover(controller, sourceView: sourceView)
    }
}

