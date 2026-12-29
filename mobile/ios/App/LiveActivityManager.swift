import Foundation
import ImpromptuIOSCore
#if canImport(ActivityKit) && os(iOS)
import ActivityKit
#endif
#if canImport(UIKit)
import UIKit
#endif

/// Thin `ActivityKit` adapter implementing `LiveActivityDriving` on iOS 16.2+ (deployment target 17.5).
/// Demo Live Activities always pass `pushType: nil`; paired Live Activities request `pushType: .token`
/// when enabled and stream `pushTokenUpdates`, `contentUpdates`, and `activityStateUpdates`.
final class ActivityKitLiveActivityDriver: LiveActivityDriving, @unchecked Sendable {
    private let enablePushTokens: Bool
    private let onPushToken: (@Sendable (String, String, Data) -> Void)?
    private let onContentUpdate: (@Sendable (String, ImpromptuActivityAttributes.ContentState) -> Void)?
    private let onActivityEnded: (@Sendable (String) -> Void)?
    private let lock = NSLock()
    private var activityObserverTasks: [String: [Task<Void, Never>]] = [:]

    init(
        enablePushTokens: Bool = false,
        onPushToken: (@Sendable (String, String, Data) -> Void)? = nil,
        onContentUpdate: (@Sendable (String, ImpromptuActivityAttributes.ContentState) -> Void)? = nil,
        onActivityEnded: (@Sendable (String) -> Void)? = nil
    ) {
        self.enablePushTokens = enablePushTokens
        self.onPushToken = onPushToken
        self.onContentUpdate = onContentUpdate
        self.onActivityEnded = onActivityEnded
    }

    deinit {
        cancelAllPushTokenTasks()
    }

    func isSupported() -> Bool {
        #if canImport(ActivityKit) && os(iOS)
        if #available(iOS 16.2, *) {
            return true
        }
        return false
        #else
        return false
        #endif
    }

    func areActivitiesEnabled() -> Bool {
        #if canImport(ActivityKit) && os(iOS)
        if #available(iOS 16.2, *) {
            return ActivityAuthorizationInfo().areActivitiesEnabled
        }
        return false
        #else
        return false
        #endif
    }

    func start(
        attributes: ImpromptuActivityAttributes,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async throws -> String {
        #if canImport(ActivityKit) && os(iOS)
        guard #available(iOS 16.2, *) else {
            throw LiveActivityError.startFailed("ActivityKit requires iOS 16.2 or newer.")
        }
        let content = ActivityContent(
            state: state,
            staleDate: staleDate,
            relevanceScore: relevanceScore
        )
        var usedPushType: PushType? = (enablePushTokens && !attributes.isDemo) ? .token : nil
        let activity: Activity<ImpromptuActivityAttributes>
        do {
            activity = try Activity.request(
                attributes: attributes,
                content: content,
                pushType: usedPushType
            )
        } catch {
            #if targetEnvironment(simulator)
            if usedPushType != nil,
               let fallback = try? Activity.request(attributes: attributes, content: content, pushType: nil) {
                usedPushType = nil
                activity = fallback
            } else {
                throw LiveActivityError.startFailed(error.localizedDescription)
            }
            #else
            throw LiveActivityError.startFailed(error.localizedDescription)
            #endif
        }
        let activityId = activity.id
        var observers: [Task<Void, Never>] = []
        if usedPushType != nil, let onPushToken {
            let instanceId = attributes.instanceId
            if let initialToken = activity.pushToken {
                onPushToken(activityId, instanceId, initialToken)
            }
            let tokenUpdates = activity.pushTokenUpdates
            observers.append(Task.detached {
                for await tokenData in tokenUpdates {
                    if Task.isCancelled { break }
                    onPushToken(activityId, instanceId, tokenData)
                }
            })
        }
        if usedPushType != nil, let onContentUpdate {
            let contentUpdates = activity.contentUpdates
            observers.append(Task.detached {
                for await updated in contentUpdates {
                    if Task.isCancelled { break }
                    onContentUpdate(activityId, updated.state)
                }
            })
        }
        if let onActivityEnded {
            let stateUpdates = activity.activityStateUpdates
            observers.append(Task.detached { [weak self] in
                for await nextState in stateUpdates {
                    if Task.isCancelled { break }
                    if nextState == .ended || nextState == .dismissed {
                        onActivityEnded(activityId)
                        self?.cancelPushTokenTask(forActivityId: activityId)
                        break
                    }
                }
            })
        }
        if !observers.isEmpty {
            storeObserverTasks(observers, forActivityId: activityId)
        }
        return activityId
        #else
        throw LiveActivityError.startFailed("ActivityKit is unavailable on this platform.")
        #endif
    }

    @discardableResult
    func update(
        activityId: String,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async -> Bool {
        #if canImport(ActivityKit) && os(iOS)
        guard #available(iOS 16.2, *) else { return false }
        guard let activity = Activity<ImpromptuActivityAttributes>.activities.first(where: {
            $0.id == activityId
        }) else {
            return false
        }
        if activity.activityState == .dismissed || activity.activityState == .ended {
            return false
        }
        let content = ActivityContent(
            state: state,
            staleDate: staleDate,
            relevanceScore: relevanceScore
        )
        await activity.update(content)
        return true
        #else
        return false
        #endif
    }

    func end(
        activityId: String,
        finalState: ImpromptuActivityAttributes.ContentState?,
        dismissal: LiveActivityDismissal
    ) async {
        cancelPushTokenTask(forActivityId: activityId)
        #if canImport(ActivityKit) && os(iOS)
        guard #available(iOS 16.2, *) else { return }
        guard let activity = Activity<ImpromptuActivityAttributes>.activities.first(where: {
            $0.id == activityId
        }) else {
            return
        }
        let finalContent = finalState.map {
            ActivityContent(state: $0, staleDate: nil, relevanceScore: $0.relevanceScore)
        }
        let policy: ActivityUIDismissalPolicy
        switch dismissal {
        case .immediate:
            policy = .immediate
        case .systemDefault:
            policy = .default
        case let .afterSeconds(seconds):
            policy = .after(Date().addingTimeInterval(max(0, seconds)))
        }
        await activity.end(finalContent, dismissalPolicy: policy)
        #endif
    }

    func endAllStale(excludingActivityId: String?) async {
        #if canImport(ActivityKit) && os(iOS)
        guard #available(iOS 16.2, *) else { return }
        for activity in Activity<ImpromptuActivityAttributes>.activities where activity.id != excludingActivityId {
            cancelPushTokenTask(forActivityId: activity.id)
            await activity.end(nil, dismissalPolicy: .immediate)
        }
        #endif
    }

    private func storeObserverTasks(_ tasks: [Task<Void, Never>], forActivityId activityId: String) {
        lock.lock()
        let previous = activityObserverTasks.updateValue(tasks, forKey: activityId)
        lock.unlock()
        previous?.forEach { $0.cancel() }
    }

    private func cancelPushTokenTask(forActivityId activityId: String) {
        lock.lock()
        let existing = activityObserverTasks.removeValue(forKey: activityId)
        lock.unlock()
        existing?.forEach { $0.cancel() }
    }

    private func cancelAllPushTokenTasks() {
        lock.lock()
        let groups = Array(activityObserverTasks.values)
        activityObserverTasks.removeAll()
        lock.unlock()
        for group in groups {
            group.forEach { $0.cancel() }
        }
    }
}

/// Host-side `@MainActor` manager driving Impromptu's Dynamic Island and Lock Screen Live Activity
/// from live `chrome_summary` updates, capability-gated `live_activity.v1` `ImpHost` envelopes, and
/// embedded Demo Mode local simulations.
@MainActor
final class LiveActivityManager {
    static let shared = LiveActivityManager(enablePushTokens: true)

    let isSupported: Bool
    private let coordinator: LiveActivityCoordinator
    private var pendingFlushTask: Task<Void, Never>?
    private var demoAutoCycleTask: Task<Void, Never>?
    private var authorizationTask: Task<Void, Never>?
    private var pushToStartTask: Task<Void, Never>?

    init(
        driver: LiveActivityDriving? = nil,
        configuration: LiveActivityCoordinator.Configuration = .init(),
        enablePushTokens: Bool = false
    ) {
        if let driver {
            self.isSupported = driver.isSupported()
            self.coordinator = LiveActivityCoordinator(driver: driver, configuration: configuration)
        } else {
            let bridgeBox = PushTokenForwarder()
            let nativeDriver = ActivityKitLiveActivityDriver(
                enablePushTokens: enablePushTokens,
                onPushToken: { activityId, instanceId, data in
                    bridgeBox.forward(activityId: activityId, fallbackInstanceId: instanceId, data: data)
                },
                onContentUpdate: { activityId, state in
                    bridgeBox.forwardContentUpdate(activityId: activityId, state: state)
                },
                onActivityEnded: { activityId in
                    bridgeBox.forwardEnded(activityId: activityId)
                }
            )
            let coord = LiveActivityCoordinator(driver: nativeDriver, configuration: configuration)
            bridgeBox.bind(coordinator: coord)
            self.isSupported = nativeDriver.isSupported()
            self.coordinator = coord
        }
        startAuthorizationObserverIfSupported()
        if enablePushTokens && driver == nil {
            startPushToStartObserverIfSupported()
        }
    }

    deinit {
        pendingFlushTask?.cancel()
        demoAutoCycleTask?.cancel()
        authorizationTask?.cancel()
        pushToStartTask?.cancel()
    }

    /// Returns `base` capabilities extended with `live_activity.v1` when supported on this device.
    func capabilities(extending base: [String]) -> [String] {
        LiveActivityBridgeContract.capabilities(base: base, isSupported: isSupported)
    }

    /// Returns `true` if `envelope` targets a `liveActivity.*` bridge operation.
    nonisolated static func handles(_ envelope: BridgeEnvelope) -> Bool {
        LiveActivityBridgeRequest.handles(envelope)
    }

    /// Registers a native-only observer for hex-encoded ActivityKit APNs push tokens.
    func setPushTokenObserver(_ observer: (@Sendable (String, String) -> Void)?) async {
        await coordinator.setPushTokenObserver(observer)
    }

    /// Registers a native-only observer for per-pairing ActivityKit push-token updates and clears.
    func setPushTokenEventObserver(_ observer: (@Sendable (LiveActivityPushTokenEvent) -> Void)?) async {
        await coordinator.setPushTokenEventObserver(observer)
    }

    /// Registers a native-only observer for ActivityKit `pushToStartToken` updates.
    func setPushToStartTokenObserver(_ observer: (@Sendable (String) -> Void)?) async {
        await coordinator.setPushToStartTokenObserver(observer)
        if let observer, let existing = await coordinator.latestPushToStartToken() {
            observer(existing)
        }
    }

    /// Clears any cached ActivityKit push token owned by `pairingId`.
    func clearPushToken(forPairingId pairingId: String) async {
        await coordinator.clearPushToken(forPairingId: pairingId)
    }

    /// Cleans up orphaned Live Activities left over from a previous launch.
    func reconcileOnLaunch() async {
        await coordinator.reconcileOnLaunch()
    }

    /// Current sanitized Live Activity status snapshot.
    func currentStatus() async -> LiveActivityStatus {
        await coordinator.status()
    }

    /// Status snapshot strictly scoped to a single `(instanceId, isDemo)` owner (never exposes
    /// another instance's or Demo Mode's active state to a backgrounded WebView slot).
    func scopedStatus(forInstanceId instanceId: String, isDemo: Bool) async -> LiveActivityStatus {
        await coordinator.status(forInstanceId: instanceId, isDemo: isDemo)
    }

    /// Raw `instanceId` of the active non-Demo Live Activity owner (used solely to resolve a
    /// redacted `instance=workspace` fallback tap back to its owning paired instance).
    func activeLiveOwnerInstanceId() async -> String? {
        await coordinator.activeLiveOwnerInstanceId()
    }

    /// Executes an already-validated `LiveActivityBridgeRequest` decoded by `ImpHostGate`.
    func handleBridgeRequest(
        _ request: LiveActivityBridgeRequest,
        instanceId: String,
        defaultWorkspaceLabel: String,
        isDemoContext: Bool,
        pairingId: String? = nil
    ) async -> JSONValue {
        let status = await coordinator.dispatch(
            request,
            instanceId: instanceId,
            defaultWorkspaceLabel: defaultWorkspaceLabel,
            isDemoContext: isDemoContext,
            pairingId: pairingId
        )
        await reconcileDemoAutoCycle(op: request.op, isDemoContext: isDemoContext)
        await scheduleDeferredFlushIfNeeded()
        return status.toJSONValue()
    }

    /// Handles a validated `live_activity.v1` `ImpHost` envelope for a paired instance or Demo Mode.
    func handleBridgeEnvelope(
        _ envelope: BridgeEnvelope,
        instanceId: String,
        defaultWorkspaceLabel: String,
        isDemoContext: Bool,
        capabilityEnabled: Bool
    ) async throws -> JSONValue {
        let reply = try await coordinator.handleBridgeEnvelope(
            envelope,
            instanceId: instanceId,
            defaultWorkspaceLabel: defaultWorkspaceLabel,
            isDemoContext: isDemoContext,
            capabilityEnabled: capabilityEnabled
        )
        await reconcileDemoAutoCycle(
            op: LiveActivityBridgeOp(rawValue: envelope.op),
            isDemoContext: isDemoContext
        )
        await scheduleDeferredFlushIfNeeded()
        return reply
    }

    /// Synchronizes Live Activity state from a structured `ChromeSummarySnapshot`.
    @discardableResult
    func sync(
        _ snapshot: ChromeSummarySnapshot,
        instanceId: String,
        workspaceLabel: String?,
        isDemo: Bool = false,
        endWhenIdle: Bool = false
    ) async -> LiveActivityStatus {
        let result = await coordinator.sync(
            snapshot: snapshot,
            instanceId: instanceId,
            workspaceLabel: workspaceLabel,
            isDemo: isDemo,
            endWhenIdle: endWhenIdle
        )
        if demoAutoCycleTask != nil && (isDemo || !(result.active && result.isDemo)) {
            cancelDemoAutoCycle()
        }
        await scheduleDeferredFlushIfNeeded()
        return result
    }

    /// Synchronizes Live Activity state directly from an SSE `chrome_summary` JSON payload.
    @discardableResult
    func applyChromeSummary(
        _ payload: JSONValue,
        instanceId: String,
        workspaceLabel: String?,
        isDemo: Bool = false,
        headline: String? = nil,
        activeForm: String? = nil,
        endWhenIdle: Bool = false
    ) async throws -> LiveActivityStatus {
        let result = try await coordinator.applyChromeSummary(
            payload,
            instanceId: instanceId,
            workspaceLabel: workspaceLabel,
            isDemo: isDemo,
            headline: headline,
            activeForm: activeForm,
            endWhenIdle: endWhenIdle
        )
        if demoAutoCycleTask != nil && (isDemo || !(result.active && result.isDemo)) {
            cancelDemoAutoCycle()
        }
        await scheduleDeferredFlushIfNeeded()
        return result
    }

    /// Starts the local Demo Mode Live Activity (optionally auto-cycling through all 4 Island states).
    @discardableResult
    func startDemoSimulation(
        workspaceLabel: String = ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
        autoCycleIntervalSeconds: TimeInterval? = nil
    ) async -> LiveActivityStatus {
        cancelDemoAutoCycle()
        cancelPendingFlush()
        let status = await coordinator.startDemo(workspaceLabel: workspaceLabel)
        if status.active, let interval = autoCycleIntervalSeconds, interval >= 3.0 {
            startDemoAutoCycle(workspaceLabel: workspaceLabel, intervalSeconds: interval)
        }
        return status
    }

    /// Toggles the local Demo Mode Live Activity on or off for one-tap TestFlight previewing.
    @discardableResult
    func toggleDemoSimulation(
        workspaceLabel: String = ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
        autoCycleIntervalSeconds: TimeInterval? = nil
    ) async -> LiveActivityStatus {
        let existing = await coordinator.status()
        if existing.active && existing.isDemo {
            return await stopDemoSimulation()
        }
        return await startDemoSimulation(
            workspaceLabel: workspaceLabel,
            autoCycleIntervalSeconds: autoCycleIntervalSeconds
        )
    }

    /// Advances the local Demo Mode Live Activity to the next simulated swarm stage.
    @discardableResult
    func stepDemoSimulation(
        defaultWorkspaceLabel: String = ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel
    ) async -> LiveActivityStatus {
        await coordinator.stepDemo(defaultWorkspaceLabel: defaultWorkspaceLabel)
    }

    /// Immediately ends and dismisses the local Demo Mode Live Activity without disturbing any
    /// unrelated live instance's deferred throttle flush.
    @discardableResult
    func stopDemoSimulation() async -> LiveActivityStatus {
        cancelDemoAutoCycle()
        let result = await coordinator.stopDemo()
        await scheduleDeferredFlushIfNeeded()
        return result
    }

    /// Synchronously claims a `UIApplication.beginBackgroundTask` assertion and schedules an
    /// immediate flush of any throttled update before iOS suspends the app. Call directly from
    /// `sceneDidEnterBackground` / `sceneDidDisconnect` (before crossing an async `Task` boundary).
    func beginBackgroundFlush(beforeFlush: (@MainActor () async -> Void)? = nil) {
        cancelPendingFlush()
        #if canImport(UIKit)
        let bgToken = BackgroundFlushToken.begin(on: UIApplication.shared)
        #endif
        let coord = coordinator
        Task { @MainActor in
            #if canImport(UIKit)
            defer { bgToken.end() }
            #endif
            if let beforeFlush {
                await beforeFlush()
            }
            _ = await coord.flushPending(force: true)
        }
    }

    /// Ends and dismisses the Live Activity on disconnect, sign-out, or credential revocation.
    func endForDisconnect(instanceId: String? = nil) async {
        if instanceId == nil {
            cancelDemoAutoCycle()
        }
        await coordinator.endForDisconnect(instanceId: instanceId)
        await scheduleDeferredFlushIfNeeded()
    }

    /// Immediately dismisses any Demo Mode Live Activity when leaving Demo Mode.
    func handleDemoExit() async {
        _ = await stopDemoSimulation()
    }

    /// Validates an `impromptu://open?...` tap URL from Dynamic Island or Lock Screen against the
    /// strict route allowlist (`needs_you`, `chat`, `tasks`, `flywheel`, `diff`). Returns `nil` for
    /// any untrusted or non-allowlisted URL so callers never feed raw URLs into `WKWebView.load`.
    nonisolated func resolveDeepLink(_ url: URL) -> LiveActivityDeepLink? {
        LiveActivityCoordinator.validateDeepLink(url)
    }

    #if canImport(UIKit)
    /// Builds a compact native action sheet to start, step, auto-cycle, or stop the Demo Mode
    /// Dynamic Island Live Activity during TestFlight testing (configuring iPad popover anchor when
    /// `sourceView` is supplied under `TARGETED_DEVICE_FAMILY = 1,2`).
    func makeDemoPreviewSheet(
        workspaceLabel: String = ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
        sourceView: UIView? = nil,
        sourceRect: CGRect? = nil,
        onUpdate: ((LiveActivityStatus) -> Void)? = nil
    ) -> UIAlertController {
        let sheet = UIAlertController(
            title: "Dynamic Island Preview",
            message: "Simulate live swarm progress and Needs You alerts in the Dynamic Island and on the Lock Screen.",
            preferredStyle: .actionSheet
        )
        if let sourceView, let popover = sheet.popoverPresentationController {
            popover.sourceView = sourceView
            popover.sourceRect = sourceRect ?? sourceView.bounds
        }
        sheet.addAction(UIAlertAction(title: "Start Live Activity", style: .default) { [weak self] _ in
            guard let self else { return }
            Task { @MainActor in
                let next = await self.startDemoSimulation(workspaceLabel: workspaceLabel)
                onUpdate?(next)
            }
        })
        sheet.addAction(UIAlertAction(title: "Next Stage", style: .default) { [weak self] _ in
            guard let self else { return }
            Task { @MainActor in
                let next = await self.stepDemoSimulation(defaultWorkspaceLabel: workspaceLabel)
                onUpdate?(next)
            }
        })
        sheet.addAction(UIAlertAction(title: "Auto-Cycle Stages (6s)", style: .default) { [weak self] _ in
            guard let self else { return }
            Task { @MainActor in
                let next = await self.startDemoSimulation(
                    workspaceLabel: workspaceLabel,
                    autoCycleIntervalSeconds: 6.0
                )
                onUpdate?(next)
            }
        })
        sheet.addAction(UIAlertAction(title: "End Live Activity", style: .destructive) { [weak self] _ in
            guard let self else { return }
            Task { @MainActor in
                let next = await self.stopDemoSimulation()
                onUpdate?(next)
            }
        })
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        return sheet
    }
    #endif

    // MARK: - Private timers & observers

    private func reconcileDemoAutoCycle(op: LiveActivityBridgeOp?, isDemoContext: Bool) async {
        guard demoAutoCycleTask != nil else { return }
        if isDemoContext && op?.cancelsDemoAutoCycle == true {
            cancelDemoAutoCycle()
            return
        }
        let global = await coordinator.status()
        if !(global.active && global.isDemo) {
            cancelDemoAutoCycle()
        }
    }

    private func scheduleDeferredFlushIfNeeded() async {
        guard let delay = await coordinator.pendingFlushDelaySeconds() else {
            cancelPendingFlush()
            return
        }
        cancelPendingFlush()
        let nanos = UInt64(max(0.05, delay) * 1_000_000_000)
        let coord = coordinator
        pendingFlushTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: nanos)
            guard !Task.isCancelled else { return }
            _ = await coord.flushPending(force: false)
            guard let self, !Task.isCancelled else { return }
            self.pendingFlushTask = nil
            // Re-arm if `Task.sleep` woke early or a newer throttled update arrived during flush.
            if await coord.pendingFlushDelaySeconds() != nil {
                await self.scheduleDeferredFlushIfNeeded()
            }
        }
    }

    private func cancelPendingFlush() {
        pendingFlushTask?.cancel()
        pendingFlushTask = nil
    }

    private func startDemoAutoCycle(workspaceLabel: String, intervalSeconds: TimeInterval) {
        let nanos = UInt64(max(3.0, intervalSeconds) * 1_000_000_000)
        let totalSteps = max(1, DemoLiveActivityScenario.steps.count - 1)
        demoAutoCycleTask = Task { @MainActor [weak self] in
            for _ in 0..<totalSteps {
                try? await Task.sleep(nanoseconds: nanos)
                guard let self, !Task.isCancelled else { return }
                let next = await self.coordinator.stepDemo(
                    defaultWorkspaceLabel: workspaceLabel,
                    onlyIfDemoActive: true
                )
                if !(next.active && next.isDemo) { break }
            }
            guard let self, !Task.isCancelled else { return }
            self.demoAutoCycleTask = nil
        }
    }

    private func cancelDemoAutoCycle() {
        demoAutoCycleTask?.cancel()
        demoAutoCycleTask = nil
    }

    private func startPushToStartObserverIfSupported() {
        #if canImport(ActivityKit) && os(iOS)
        guard #available(iOS 17.2, *) else { return }
        let coord = coordinator
        pushToStartTask = Task.detached {
            if let initial = Activity<ImpromptuActivityAttributes>.pushToStartToken {
                await coord.recordPushToStartToken(initial)
            }
            for await tokenData in Activity<ImpromptuActivityAttributes>.pushToStartTokenUpdates {
                if Task.isCancelled { break }
                await coord.recordPushToStartToken(tokenData)
            }
        }
        #endif
    }

    private func startAuthorizationObserverIfSupported() {
        #if canImport(ActivityKit) && os(iOS)
        guard #available(iOS 16.2, *) else { return }
        let coord = coordinator
        authorizationTask = Task.detached { [weak self] in
            let info = ActivityAuthorizationInfo()
            for await enabled in info.activityEnablementUpdates {
                if Task.isCancelled { break }
                _ = await coord.handleAuthorizationChanged(enabled: enabled)
                if !enabled {
                    await MainActor.run { [weak self] in
                        self?.cancelDemoAutoCycle()
                        self?.cancelPendingFlush()
                    }
                }
            }
        }
        #endif
    }
}

/// Thread-safe weak trampoline wiring `ActivityKitLiveActivityDriver`'s token stream into
/// `LiveActivityCoordinator` without forming a `coordinator -> driver -> forwarder -> coordinator` cycle.
private final class PushTokenForwarder: @unchecked Sendable {
    private let lock = NSLock()
    private weak var coordinator: LiveActivityCoordinator?

    func bind(coordinator: LiveActivityCoordinator) {
        lock.lock()
        self.coordinator = coordinator
        lock.unlock()
    }

    func forward(activityId: String, fallbackInstanceId _: String, data: Data) {
        lock.lock()
        let coord = coordinator
        lock.unlock()
        guard let coord else { return }
        Task {
            await coord.recordPushToken(data, forActivityId: activityId)
        }
    }

    func forwardContentUpdate(activityId: String, state: ImpromptuActivityAttributes.ContentState) {
        lock.lock()
        let coord = coordinator
        lock.unlock()
        guard let coord else { return }
        Task {
            await coord.handleRemoteContentUpdate(activityId: activityId, state: state)
        }
    }

    func forwardEnded(activityId: String) {
        lock.lock()
        let coord = coordinator
        lock.unlock()
        guard let coord else { return }
        Task {
            await coord.handleRemoteActivityEnded(activityId: activityId)
        }
    }
}

#if canImport(UIKit)
/// One-shot `UIBackgroundTaskIdentifier` guard ensuring Live Activity and outbox flushes finish
/// before iOS suspends the process, ending synchronously on the main thread upon expiration.
final class BackgroundFlushToken: @unchecked Sendable {
    private let lock = NSLock()
    private var identifier: UIBackgroundTaskIdentifier = .invalid
    private var finished = false

    @MainActor
    static func begin(
        on application: UIApplication,
        name: String = "ImpromptuLiveActivityFlush",
        onExpire: (@Sendable () -> Void)? = nil
    ) -> BackgroundFlushToken {
        let token = BackgroundFlushToken()
        let taskId = application.beginBackgroundTask(withName: name) {
            onExpire?()
            token.end()
        }
        token.store(taskId)
        return token
    }

    private func store(_ taskId: UIBackgroundTaskIdentifier) {
        lock.lock()
        let shouldEndImmediately = finished && taskId != .invalid
        if !finished {
            identifier = taskId
        }
        lock.unlock()
        if shouldEndImmediately {
            Self.endTask(taskId)
        }
    }

    func end() {
        lock.lock()
        finished = true
        let taskId = identifier
        identifier = .invalid
        lock.unlock()
        guard taskId != .invalid else { return }
        Self.endTask(taskId)
    }

    private static func endTask(_ taskId: UIBackgroundTaskIdentifier) {
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                UIApplication.shared.endBackgroundTask(taskId)
            }
        } else {
            DispatchQueue.main.async {
                UIApplication.shared.endBackgroundTask(taskId)
            }
        }
    }
}
#endif
