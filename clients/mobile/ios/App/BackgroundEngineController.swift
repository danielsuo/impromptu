import BackgroundTasks
import Foundation
import ImpromptuIOSCore
import UIKit
import UserNotifications

/// Per-`pairing_id` `URLSessionConfiguration.background` upload dispatcher.
/// Each pairing gets its own cookieless background session identifier so tokens,
/// uploads, and disconnect cancellations never cross instance boundaries. Because
/// iOS background `URLSession` tasks always follow HTTP redirects automatically
/// without calling redirect delegates, this dispatcher cancels off-origin TLS
/// server-trust challenges and rejects responses whose final URL leaves the
/// original request's origin or path.
final class BackgroundURLSessionDispatcher: NSObject, BackgroundUploadDispatching, URLSessionDataDelegate, @unchecked Sendable {
    typealias CompletionCallback = @Sendable (String, String, HTTPResponse?, String?) async -> Void
    typealias ExpectedOriginProvider = @Sendable (String) -> WebOrigin?

    private struct TaskKey: Hashable {
        let sessionId: String
        let taskId: Int
    }

    private struct TaskBuffer {
        let pairingId: String
        let clientOpId: String
        let originalURL: URL?
        var response: HTTPURLResponse?
        var data = Data()
        var truncated = false
        var waiter: CheckedContinuation<BackgroundUploadResult, Never>?
    }

    private static let maxResponseBytes = 64 * 1024
    private static let inlineWaitSeconds: TimeInterval = 12.0
    private static let invalidationWaitSeconds: TimeInterval = 5.0

    private let bundleIdentifier: String
    private let sharedContainerIdentifier: String?
    private let lock = NSLock()
    private var sessions: [String: URLSession] = [:]
    private var invalidatingSessions: [String: URLSession] = [:]
    private var invalidationWaiters: [String: [UUID: CheckedContinuation<Void, Never>]] = [:]
    private var cancelGenerations: [String: UInt64] = [:]
    private var expectedOrigins: [String: WebOrigin] = [:]
    private var buffers: [TaskKey: TaskBuffer] = [:]
    private var systemCompletionHandlers: [String: [() -> Void]] = [:]
    private var pendingCompletionTasks: [String: Set<UUID>] = [:]
    private var finishedSystemEvents = Set<String>()
    private var onTaskCompleted: CompletionCallback?
    private var expectedOriginProvider: ExpectedOriginProvider?

    init(bundleIdentifier: String, sharedContainerIdentifier: String?) {
        self.bundleIdentifier = bundleIdentifier
        self.sharedContainerIdentifier = sharedContainerIdentifier
        super.init()
    }

    func setCompletionCallback(_ callback: CompletionCallback?) {
        lock.lock()
        onTaskCompleted = callback
        lock.unlock()
    }

    func setExpectedOriginProvider(_ provider: ExpectedOriginProvider?) {
        lock.lock()
        expectedOriginProvider = provider
        lock.unlock()
    }

    func handleSystemEvents(forIdentifier identifier: String, completionHandler: @escaping () -> Void) {
        guard BackgroundOutboxEngine.pairingId(
            fromSessionIdentifier: identifier,
            bundleIdentifier: bundleIdentifier
        ) != nil else {
            DispatchQueue.main.async(execute: completionHandler)
            return
        }
        lock.lock()
        systemCompletionHandlers[identifier, default: []].append(completionHandler)
        if invalidatingSessions[identifier] == nil {
            _ = sessionLocked(forIdentifier: identifier)
        }
        lock.unlock()
    }

    func enqueueUpload(_ request: BackgroundUploadRequest) async throws -> BackgroundUploadResult {
        let sessionId = request.sessionIdentifier
        let cancelGen = lock.withLock { cancelGenerations[sessionId, default: 0] }
        guard await waitForInvalidationIfNeeded(sessionId, expectedCancelGeneration: cancelGen) else {
            return lock.withLock { cancelGenerations[sessionId, default: 0] != cancelGen }
                ? .interrupted("cancelled")
                : .interrupted("session invalidating")
        }
        guard let bgSession = session(forIdentifier: sessionId, expectedCancelGeneration: cancelGen) else {
            return lock.withLock { cancelGenerations[sessionId, default: 0] != cancelGen }
                ? .interrupted("cancelled")
                : .interrupted("session invalidating")
        }
        if let origin = WebOrigin.from(url: request.url) {
            let recorded: Bool = lock.withLock {
                guard cancelGenerations[sessionId, default: 0] == cancelGen,
                      sessions[sessionId] === bgSession else {
                    return false
                }
                expectedOrigins[sessionId] = origin
                return true
            }
            guard recorded else {
                return .interrupted("cancelled")
            }
        }
        let existingTasks = await bgSession.allTasks
        guard lock.withLock({
            cancelGenerations[sessionId, default: 0] == cancelGen && sessions[sessionId] === bgSession
        }) else {
            return .interrupted("cancelled")
        }
        if existingTasks.contains(where: {
            $0.taskDescription == request.clientOpId
                && ($0.state == .running || $0.state == .suspended)
        }) {
            return .deferredToSystem
        }

        var urlRequest = URLRequest(
            url: request.url,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: request.timeoutSeconds
        )
        urlRequest.httpMethod = HTTPMethod.post.rawValue
        urlRequest.httpShouldHandleCookies = false
        for (name, value) in request.headers {
            urlRequest.setValue(value, forHTTPHeaderField: name)
        }

        let createdTask: URLSessionUploadTask? = lock.withLock {
            guard cancelGenerations[sessionId, default: 0] == cancelGen,
                  sessions[sessionId] === bgSession,
                  FileManager.default.fileExists(atPath: request.fileURL.path) else {
                return nil
            }
            let upload = bgSession.uploadTask(with: urlRequest, fromFile: request.fileURL)
            upload.taskDescription = request.clientOpId
            return upload
        }
        guard let task = createdTask else {
            return .interrupted("cancelled")
        }
        let key = TaskKey(sessionId: sessionId, taskId: task.taskIdentifier)

        let graceTimer = Task.detached { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(Self.inlineWaitSeconds * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.detachWaiter(for: key, result: .deferredToSystem)
        }
        defer { graceTimer.cancel() }

        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                lock.lock()
                guard cancelGenerations[sessionId, default: 0] == cancelGen,
                      sessions[sessionId] === bgSession else {
                    lock.unlock()
                    task.cancel()
                    continuation.resume(returning: .interrupted("cancelled"))
                    return
                }
                if Task.isCancelled {
                    buffers[key] = TaskBuffer(
                        pairingId: request.pairingId,
                        clientOpId: request.clientOpId,
                        originalURL: request.url,
                        waiter: nil
                    )
                    lock.unlock()
                    task.resume()
                    continuation.resume(returning: .deferredToSystem)
                    return
                }
                buffers[key] = TaskBuffer(
                    pairingId: request.pairingId,
                    clientOpId: request.clientOpId,
                    originalURL: request.url,
                    waiter: continuation
                )
                lock.unlock()
                task.resume()
            }
        } onCancel: {
            // Keep the system background upload alive across app suspension; only wipe cancels it.
            self.detachWaiter(for: key, result: .deferredToSystem)
        }
    }

    func cancelSystemEvents(forIdentifier identifier: String, completionHandler: @escaping () -> Void) {
        lock.lock()
        systemCompletionHandlers[identifier, default: []].append(completionHandler)
        lock.unlock()
        cancelAllSync(sessionIdentifier: identifier, reattachIfNeeded: true)
    }

    func cancelAll(pairingId: String, sessionIdentifier: String, reattachIfNeeded: Bool) async {
        _ = pairingId
        cancelAllSync(sessionIdentifier: sessionIdentifier, reattachIfNeeded: reattachIfNeeded)
    }

    private func cancelAllSync(sessionIdentifier: String, reattachIfNeeded: Bool) {
        lock.lock()
        cancelGenerations[sessionIdentifier, default: 0] &+= 1
        let active = sessions.removeValue(forKey: sessionIdentifier)
        expectedOrigins.removeValue(forKey: sessionIdentifier)
        let matchingKeys = buffers.keys.filter { $0.sessionId == sessionIdentifier }
        var waiters: [CheckedContinuation<BackgroundUploadResult, Never>] = []
        for key in matchingKeys {
            if let waiter = buffers.removeValue(forKey: key)?.waiter {
                waiters.append(waiter)
            }
        }
        let invWaiters = Array((invalidationWaiters.removeValue(forKey: sessionIdentifier) ?? [:]).values)
        let handlers = systemCompletionHandlers.removeValue(forKey: sessionIdentifier) ?? []
        pendingCompletionTasks.removeValue(forKey: sessionIdentifier)
        finishedSystemEvents.remove(sessionIdentifier)
        let toInvalidate: URLSession?
        if let active {
            invalidatingSessions[sessionIdentifier] = active
            toInvalidate = active
        } else if reattachIfNeeded, invalidatingSessions[sessionIdentifier] == nil {
            // Re-attach after cold relaunch so deferred nsurlsessiond uploads are cancelled.
            let reattached = makeBackgroundSession(identifier: sessionIdentifier)
            invalidatingSessions[sessionIdentifier] = reattached
            toInvalidate = reattached
        } else {
            toInvalidate = nil
        }
        lock.unlock()

        for waiter in waiters {
            waiter.resume(returning: .interrupted("cancelled"))
        }
        for invWaiter in invWaiters {
            invWaiter.resume()
        }
        toInvalidate?.invalidateAndCancel()
        for handler in handlers {
            DispatchQueue.main.async(execute: handler)
        }
    }

    private func waitForInvalidationIfNeeded(
        _ identifier: String,
        expectedCancelGeneration: UInt64
    ) async -> Bool {
        let fastResult: Bool? = lock.withLock {
            if cancelGenerations[identifier, default: 0] != expectedCancelGeneration {
                return false
            }
            return invalidatingSessions[identifier] == nil ? true : nil
        }
        if let fastResult {
            return fastResult
        }
        let waiterId = UUID()
        let timeout = Task.detached { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(Self.invalidationWaitSeconds * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.resumeInvalidationWaiter(identifier: identifier, waiterId: waiterId)
        }
        defer { timeout.cancel() }
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                lock.lock()
                if cancelGenerations[identifier, default: 0] != expectedCancelGeneration
                    || invalidatingSessions[identifier] == nil
                    || Task.isCancelled {
                    lock.unlock()
                    continuation.resume()
                    return
                }
                invalidationWaiters[identifier, default: [:]][waiterId] = continuation
                lock.unlock()
            }
        } onCancel: {
            self.resumeInvalidationWaiter(identifier: identifier, waiterId: waiterId)
        }
        return lock.withLock {
            cancelGenerations[identifier, default: 0] == expectedCancelGeneration
                && invalidatingSessions[identifier] == nil
        }
    }

    private func resumeInvalidationWaiter(identifier: String, waiterId: UUID) {
        lock.lock()
        let waiter = invalidationWaiters[identifier]?.removeValue(forKey: waiterId)
        if invalidationWaiters[identifier]?.isEmpty == true {
            invalidationWaiters.removeValue(forKey: identifier)
        }
        lock.unlock()
        waiter?.resume()
    }

    private func session(forIdentifier identifier: String, expectedCancelGeneration: UInt64) -> URLSession? {
        lock.lock()
        defer { lock.unlock() }
        guard cancelGenerations[identifier, default: 0] == expectedCancelGeneration,
              invalidatingSessions[identifier] == nil else {
            return nil
        }
        return sessionLocked(forIdentifier: identifier)
    }

    private func sessionLocked(forIdentifier identifier: String) -> URLSession {
        if let existing = sessions[identifier] {
            return existing
        }
        let created = makeBackgroundSession(identifier: identifier)
        sessions[identifier] = created
        return created
    }

    private func makeBackgroundSession(identifier: String) -> URLSession {
        let config = URLSessionConfiguration.background(withIdentifier: identifier)
        config.httpShouldSetCookies = false
        config.httpCookieAcceptPolicy = .never
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.urlCache = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.isDiscretionary = false
        config.sessionSendsLaunchEvents = true
        config.timeoutIntervalForRequest = ImpromptuConstants.backgroundUploadTimeoutSeconds
        config.timeoutIntervalForResource = 300
        if let sharedContainerIdentifier,
           FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: sharedContainerIdentifier) != nil {
            config.sharedContainerIdentifier = sharedContainerIdentifier
        }
        return URLSession(configuration: config, delegate: self, delegateQueue: nil)
    }

    private func detachWaiter(for key: TaskKey, result: BackgroundUploadResult) {
        lock.lock()
        let waiter = buffers[key]?.waiter
        buffers[key]?.waiter = nil
        lock.unlock()
        waiter?.resume(returning: result)
    }

    private func expectedOrigin(forSessionId sessionId: String, task: URLSessionTask?) -> WebOrigin? {
        if let url = task?.originalRequest?.url, let origin = WebOrigin.from(url: url) {
            return origin
        }
        lock.lock()
        let cached = expectedOrigins[sessionId]
        let provider = expectedOriginProvider
        lock.unlock()
        if let cached { return cached }
        guard let provider,
              let pairingId = BackgroundOutboxEngine.pairingId(
                  fromSessionIdentifier: sessionId,
                  bundleIdentifier: bundleIdentifier
              ) else {
            return nil
        }
        return provider(pairingId)
    }

    private func handleChallenge(
        _ challenge: URLAuthenticationChallenge,
        session: URLSession,
        task: URLSessionTask?,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        let space = challenge.protectionSpace
        guard !space.isProxy(),
              space.authenticationMethod == NSURLAuthenticationMethodServerTrust else {
            completionHandler(.performDefaultHandling, nil)
            return
        }
        guard let sessionId = session.configuration.identifier,
              BackgroundOutboxEngine.matchesServerTrustOrigin(
                  host: space.host,
                  port: space.port,
                  expectedOrigin: expectedOrigin(forSessionId: sessionId, task: task)
              ) else {
            completionHandler(.cancelAuthenticationChallenge, nil)
            return
        }
        completionHandler(.performDefaultHandling, nil)
    }

    func urlSession(_ session: URLSession, didBecomeInvalidWithError error: Error?) {
        _ = error
        guard let sessionId = session.configuration.identifier else { return }
        lock.lock()
        if sessions[sessionId] === session {
            sessions.removeValue(forKey: sessionId)
        }
        var waiters: [CheckedContinuation<Void, Never>] = []
        if invalidatingSessions[sessionId] === session {
            invalidatingSessions.removeValue(forKey: sessionId)
            waiters = Array((invalidationWaiters.removeValue(forKey: sessionId) ?? [:]).values)
            if !(systemCompletionHandlers[sessionId]?.isEmpty ?? true) {
                _ = sessionLocked(forIdentifier: sessionId)
            }
        }
        lock.unlock()
        for waiter in waiters {
            waiter.resume()
        }
    }

    func urlSession(
        _ session: URLSession,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        handleChallenge(challenge, session: session, task: nil, completionHandler: completionHandler)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        handleChallenge(challenge, session: session, task: task, completionHandler: completionHandler)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        guard let sessionId = session.configuration.identifier else { return }
        let key = TaskKey(sessionId: sessionId, taskId: dataTask.taskIdentifier)
        lock.lock()
        guard sessions[sessionId] === session else {
            lock.unlock()
            return
        }
        var buf = buffers[key]
        if buf == nil,
           let pairingId = BackgroundOutboxEngine.pairingId(fromSessionIdentifier: sessionId, bundleIdentifier: bundleIdentifier),
           let opId = dataTask.taskDescription {
            buf = TaskBuffer(
                pairingId: pairingId,
                clientOpId: opId,
                originalURL: dataTask.originalRequest?.url,
                response: dataTask.response as? HTTPURLResponse
            )
        }
        if var activeBuf = buf {
            let remaining = Self.maxResponseBytes - activeBuf.data.count
            if data.count > remaining {
                activeBuf.truncated = true
            }
            if remaining > 0 {
                activeBuf.data.append(data.prefix(remaining))
            }
            buffers[key] = activeBuf
        }
        lock.unlock()
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let sessionId = session.configuration.identifier else { return }
        let key = TaskKey(sessionId: sessionId, taskId: task.taskIdentifier)
        lock.lock()
        guard sessions[sessionId] === session else {
            lock.unlock()
            return
        }
        let buf = buffers.removeValue(forKey: key)
        let callback = onTaskCompleted
        let pairingId = buf?.pairingId
            ?? BackgroundOutboxEngine.pairingId(fromSessionIdentifier: sessionId, bundleIdentifier: bundleIdentifier)
        let opId = buf?.clientOpId ?? task.taskDescription
        let completionToken: UUID?
        if buf?.waiter == nil, pairingId != nil, opId != nil, callback != nil {
            let token = UUID()
            pendingCompletionTasks[sessionId, default: []].insert(token)
            completionToken = token
        } else {
            completionToken = nil
        }
        lock.unlock()

        let originalURL = buf?.originalURL ?? task.originalRequest?.url
        var httpResp: HTTPResponse?
        var effectiveError = error?.localizedDescription
        if effectiveError == nil {
            if let http = buf?.response ?? (task.response as? HTTPURLResponse) {
                if !BackgroundOutboxEngine.isSameUploadTarget(responseURL: http.url, originalRequestURL: originalURL) {
                    effectiveError = "redirected off upload target"
                } else if buf?.truncated == true {
                    effectiveError = "response exceeded \(Self.maxResponseBytes) bytes"
                } else {
                    var headers: [String: String] = [:]
                    for (rawKey, rawVal) in http.allHeaderFields {
                        if let k = rawKey as? String {
                            headers[k.lowercased()] = String(describing: rawVal)
                        }
                    }
                    httpResp = HTTPResponse(statusCode: http.statusCode, headers: headers, body: buf?.data ?? Data())
                }
            } else {
                effectiveError = "missing HTTP response"
            }
        }

        if let waiter = buf?.waiter {
            if let effectiveError {
                waiter.resume(returning: .interrupted(effectiveError))
            } else if let httpResp {
                waiter.resume(returning: .completed(httpResp))
            } else {
                waiter.resume(returning: .interrupted("missing HTTP response"))
            }
            return
        }

        if let pairingId, let opId, let callback, let completionToken {
            let finalResp = httpResp
            let finalError = effectiveError
            Task { [weak self] in
                await callback(pairingId, opId, finalResp, finalError)
                self?.finishPendingCompletion(sessionId: sessionId, token: completionToken)
            }
        }
    }

    private func finishPendingCompletion(sessionId: String, token: UUID) {
        lock.lock()
        pendingCompletionTasks[sessionId]?.remove(token)
        if pendingCompletionTasks[sessionId]?.isEmpty == true {
            pendingCompletionTasks.removeValue(forKey: sessionId)
        }
        let handlers: [() -> Void]
        if (pendingCompletionTasks[sessionId]?.isEmpty ?? true),
           finishedSystemEvents.remove(sessionId) != nil {
            handlers = systemCompletionHandlers.removeValue(forKey: sessionId) ?? []
        } else {
            handlers = []
        }
        lock.unlock()
        for handler in handlers {
            DispatchQueue.main.async(execute: handler)
        }
    }

    func urlSessionDidFinishEvents(forBackgroundURLSession session: URLSession) {
        guard let sessionId = session.configuration.identifier else { return }
        lock.lock()
        guard sessions[sessionId] === session else {
            lock.unlock()
            return
        }
        let handlers: [() -> Void]
        if pendingCompletionTasks[sessionId]?.isEmpty ?? true {
            finishedSystemEvents.remove(sessionId)
            handlers = systemCompletionHandlers.removeValue(forKey: sessionId) ?? []
        } else {
            finishedSystemEvents.insert(sessionId)
            handlers = []
        }
        lock.unlock()
        for handler in handlers {
            DispatchQueue.main.async(execute: handler)
        }
    }
}

/// Thread-safe bridge delegating foreground token refreshes to `PairingCoordinator` when attached,
/// and falling back to direct `POST /api/auth/token` during headless background launches.
private final class CoordinatorRefreshBridge: @unchecked Sendable {
    private let lock = NSLock()
    private weak var coordinator: PairingCoordinator?

    func bind(_ coordinator: PairingCoordinator?) {
        lock.lock()
        self.coordinator = coordinator
        lock.unlock()
    }

    func current() -> PairingCoordinator? {
        lock.lock()
        defer { lock.unlock() }
        return coordinator
    }
}

/// One-shot `BGTask.setTaskCompleted(success:)` guard shared between work and expiration handlers.
private final class BGTaskCompletionGuard: @unchecked Sendable {
    private let lock = NSLock()
    private let task: BGTask
    private var completed = false

    init(_ task: BGTask) {
        self.task = task
    }

    func finish(success: Bool) {
        lock.lock()
        guard !completed else {
            lock.unlock()
            return
        }
        completed = true
        lock.unlock()
        task.setTaskCompleted(success: success)
    }
}

@MainActor
protocol BackgroundEngineHostDelegate: AnyObject {
    func backgroundEngine(_ engine: BackgroundEngineController, didStageDelta delta: StagedDeltaRecord, forPairingId pairingId: String)
    func backgroundEngine(_ engine: BackgroundEngineController, didSettleOutboxReceipts receipts: [BackgroundOutboxReceipt], forPairingId pairingId: String)
    func backgroundEngine(_ engine: BackgroundEngineController, didUpdateRegistry registry: InstanceRegistry)
    func backgroundEngine(_ engine: BackgroundEngineController, didReceiveDeepLink deepLink: NotificationDeepLink)
    func backgroundEngine(_ engine: BackgroundEngineController, didDetectRevocation pairingId: String)
    func backgroundEngine(_ engine: BackgroundEngineController, didUpdateUIBundle status: UIBundleStatus)
    func backgroundEngineCurrentEnvironment(_ engine: BackgroundEngineController) -> NetworkEnvironment
    func backgroundEngineIsDemoActive(_ engine: BackgroundEngineController) -> Bool
}

struct ZoneAPushModeResult: Sendable {
    let ok: Bool
    let status: PushBridgeStatus
    let reason: String?
    let registry: InstanceRegistry

    func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "ok": .bool(ok),
            "status": .string(status.rawValue),
            "registry": registry.toJSONValue(),
        ]
        if let reason { obj["reason"] = .string(reason) }
        return .object(obj)
    }
}

/// Host-side coordinator connecting APNs, `UNUserNotificationCenter`, `BGTaskScheduler`,
/// shared App Group `AppGroupDeltaCache`, lock-safe `BackgroundOutboxEngine`, and
/// ActivityKit Live Activity push tokens. Strictly isolates and skips Demo Mode.
@MainActor
final class BackgroundEngineController: NSObject, UNUserNotificationCenterDelegate {
    static let shared = BackgroundEngineController(configuration: AppConfiguration.current())

    let configuration: AppConfiguration
    let credentialStore: KeychainCredentialStore
    let pushStore: KeychainPushCredentialStore
    let registryStore: UserDefaultsRegistryStore
    let apiClient: ImpromptuAPIClient
    let cache: AppGroupDeltaCache
    let registration: PushRegistrationCoordinator
    let deltaFetcher: BackgroundDeltaFetcher
    let outbox: BackgroundOutboxEngine
    let uploadDispatcher: BackgroundURLSessionDispatcher
    let uiBundleChannelConfig: UIBundleChannelConfig
    let uiBundleManager: UIBundleManager

    weak var delegate: BackgroundEngineHostDelegate?
    private weak var coordinator: PairingCoordinator?
    private weak var liveActivityManager: LiveActivityManager?
    private let refreshBridge = CoordinatorRefreshBridge()
    private let tokenProvider: CredentialStoreBearerProvider
    private let networkMonitor = NetworkEnvironmentMonitor()

    private var registeredBGTasks = false
    private var latestAPNSTokenHex: String?
    private var apnsTokenWaiters: [UUID: CheckedContinuation<String?, Never>] = [:]
    private var pendingDeepLinks: [NotificationDeepLink] = []
    private var pendingRevocations = Set<String>()
    private var pendingLiveActivityTokens: [String: String] = [:]
    private var pushModeGenerations: [String: UInt64] = [:]
    private var activePushModeCount: [String: Int] = [:]
    private var isRotatingSubscriptions = false
    private var latestPushToStartTokenHex: String?
    private var activeOutboxFlushTask: Task<Void, Never>?
    private var activeForegroundPairingId: String?

    var appRefreshTaskIdentifier: String {
        configuration.bundleIdentifier + ImpromptuConstants.bgAppRefreshTaskSuffix
    }

    var bundleProcessingTaskIdentifier: String {
        configuration.bundleIdentifier + ImpromptuConstants.bgBundleProcessingTaskSuffix
    }

    init(configuration: AppConfiguration) {
        self.configuration = configuration
        let credStore = KeychainCredentialStore(
            service: configuration.keychainService,
            accessGroup: configuration.appGroupIdentifier,
            migrateLegacyDefaultGroup: true
        )
        let pushStore = KeychainPushCredentialStore(
            service: configuration.pushKeychainService,
            accessGroup: configuration.appGroupIdentifier
        )
        let registryStore = UserDefaultsRegistryStore()
        let transport = URLSessionHTTPTransport()
        let apiClient = ImpromptuAPIClient(transport: transport, appVersion: configuration.appVersion)
        let appSupportURL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory.appendingPathComponent("impromptu-support", isDirectory: true)
        let containerURL = AppGroupDeltaCache.resolveContainerURL(
            appGroupIdentifier: configuration.appGroupIdentifier,
            fallbackBaseURL: appSupportURL
        )
        let cache = AppGroupDeltaCache(rootURL: containerURL)
        let bridge = self.refreshBridge
        let tokenProvider = CredentialStoreBearerProvider(
            credentialStore: credStore,
            apiClient: apiClient,
            refreshTimeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0,
            refreshDelegate: { pairingId, serverURL, expectedInstanceId in
                guard let coord = bridge.current() else { return nil }
                return try await coord.refreshTokensSingleFlight(
                    pairingId: pairingId,
                    serverURL: serverURL,
                    expectedInstanceId: expectedInstanceId
                )
            },
            cache: cache
        )
        let dispatcher = BackgroundURLSessionDispatcher(
            bundleIdentifier: configuration.bundleIdentifier,
            sharedContainerIdentifier: configuration.appGroupIdentifier
        )
        let bundledUIBundleURL = Bundle.main.resourceURL?
            .appendingPathComponent(ImpromptuConstants.bundledUIBundleDirectory, isDirectory: true)
        let bundledZoneAURL = Bundle.main.resourceURL?
            .appendingPathComponent(ImpromptuConstants.bundledZoneADirectory, isDirectory: true)
        let channelConfig = UIBundleManager.resolveChannelConfig(infoDictionary: Bundle.main.infoDictionary)

        self.credentialStore = credStore
        self.pushStore = pushStore
        self.registryStore = registryStore
        self.apiClient = apiClient
        self.cache = cache
        self.tokenProvider = tokenProvider
        self.uploadDispatcher = dispatcher
        self.registration = PushRegistrationCoordinator(
            bundleIdentifier: configuration.bundleIdentifier,
            defaultRelayURL: configuration.pushRelayURL,
            transport: transport,
            tokenProvider: tokenProvider,
            pushStore: pushStore,
            cache: cache
        )
        self.deltaFetcher = BackgroundDeltaFetcher(
            transport: transport,
            tokenProvider: tokenProvider,
            cache: cache
        )
        self.outbox = BackgroundOutboxEngine(
            bundleIdentifier: configuration.bundleIdentifier,
            cache: cache,
            transport: transport,
            uploadDispatcher: dispatcher,
            tokenProvider: tokenProvider
        )
        self.uiBundleChannelConfig = channelConfig
        self.uiBundleManager = UIBundleManager(
            appSupportURL: appSupportURL,
            bundledURL: bundledUIBundleURL,
            bundledZoneAURL: bundledZoneAURL,
            appVersion: configuration.appVersion,
            requiredPublicKeyHex: channelConfig.requiredPublicKeyHex,
            defaultManifestURL: channelConfig.defaultManifestURL
        )
        super.init()

        let outboxActor = self.outbox
        dispatcher.setExpectedOriginProvider { pairingId in
            guard let profile = try? cache.profile(forPairingId: pairingId),
                  let serverURL = try? NormalizedServerURL.parse(profile.baseURL, requireExplicitScheme: true) else {
                return nil
            }
            return serverURL.origin
        }
        dispatcher.setCompletionCallback { [weak self] pairingId, clientOpId, response, errorDesc in
            guard let receipt = await outboxActor.recordBackgroundUploadCompletion(
                pairingId: pairingId,
                clientOpId: clientOpId,
                response: response,
                errorDescription: errorDesc
            ) else {
                return
            }
            await MainActor.run { [weak self] in
                guard let self else { return }
                self.delegate?.backgroundEngine(self, didSettleOutboxReceipts: [receipt], forPairingId: pairingId)
            }
        }
    }

    // MARK: - Launch & Host Binding

    func registerBackgroundTasks() {
        UNUserNotificationCenter.current().delegate = self
        guard !registeredBGTasks else { return }
        registeredBGTasks = true
        networkMonitor.start()

        BGTaskScheduler.shared.register(
            forTaskWithIdentifier: appRefreshTaskIdentifier,
            using: nil
        ) { [weak self] task in
            guard let refreshTask = task as? BGAppRefreshTask else {
                task.setTaskCompleted(success: false)
                return
            }
            Task { @MainActor [weak self] in
                guard let self else {
                    refreshTask.setTaskCompleted(success: false)
                    return
                }
                self.handleAppRefreshTask(refreshTask)
            }
        }

        BGTaskScheduler.shared.register(
            forTaskWithIdentifier: bundleProcessingTaskIdentifier,
            using: nil
        ) { [weak self] task in
            guard let processingTask = task as? BGProcessingTask else {
                task.setTaskCompleted(success: false)
                return
            }
            Task { @MainActor [weak self] in
                guard let self else {
                    processingTask.setTaskCompleted(success: false)
                    return
                }
                self.handleBundleProcessingTask(processingTask)
            }
        }

        if let profiles = try? cache.allProfiles(), profiles.contains(where: \.pushEnabled) {
            UIApplication.shared.registerForRemoteNotifications()
        }
    }

    func attach(
        coordinator: PairingCoordinator,
        liveActivityManager: LiveActivityManager,
        delegate: BackgroundEngineHostDelegate
    ) {
        self.coordinator = coordinator
        self.liveActivityManager = liveActivityManager
        self.delegate = delegate
        refreshBridge.bind(coordinator)

        Task { [weak self] in
            await coordinator.setBackgroundLifecycleHooks(
                onDisconnect: { [weak self] pairingId, serverURL, creds, attemptRemote in
                    guard let self else { return }
                    await self.handleDisconnect(
                        pairingId: pairingId,
                        serverURL: serverURL,
                        credentials: creds,
                        attemptRemote: attemptRemote
                    )
                },
                onAuthExpiry: { [weak self] pairingId in
                    guard let self else { return }
                    await self.handleAuthExpiry(pairingId: pairingId)
                },
                onDeviceChanged: { [weak self] pairingId in
                    guard let self else { return }
                    await self.handleDeviceChanged(pairingId: pairingId)
                }
            )
            await liveActivityManager.setPushTokenEventObserver { [weak self] event in
                Task { @MainActor [weak self] in
                    await self?.handleLiveActivityPushTokenEvent(event)
                }
            }
            await liveActivityManager.setPushToStartTokenObserver { [weak self] tokenHex in
                Task { @MainActor [weak self] in
                    self?.latestPushToStartTokenHex = tokenHex
                }
            }
            await MainActor.run { [weak self] in
                guard let self else { return }
                let revoked = self.pendingRevocations.sorted()
                self.pendingRevocations.removeAll()
                for pairingId in revoked {
                    self.delegate?.backgroundEngine(self, didDetectRevocation: pairingId)
                }
                let queued = self.pendingDeepLinks
                self.pendingDeepLinks.removeAll()
                for link in queued {
                    self.delegate?.backgroundEngine(self, didReceiveDeepLink: link)
                }
            }
            if let self {
                await self.reconcileWithRegistry()
            }
        }
    }

    func reconcileWithRegistry() async {
        guard let coordinator else { return }
        if let registry = try? await coordinator.currentRegistry() {
            await registration.syncProfiles(from: registry, credentialStore: credentialStore)
        }
        await syncBadgesToRegistryAndSystem()
        if let profiles = try? cache.allProfiles(), profiles.contains(where: \.pushEnabled) {
            if latestAPNSTokenHex == nil {
                UIApplication.shared.registerForRemoteNotifications()
            } else {
                await rotateDueSubscriptions()
            }
        }
    }

    func syncProfiles(from registry: InstanceRegistry) async {
        await registration.syncProfiles(from: registry, credentialStore: credentialStore)
        applySystemBadge((try? cache.totalBadgeCount()) ?? 0)
    }

    // MARK: - APNs & Silent Push

    func didRegisterForRemoteNotifications(deviceToken: Data) {
        guard let hex = try? PushCrypto.normalizePushTokenHex(PushCrypto.hexEncode(deviceToken)) else {
            didFailToRegisterForRemoteNotifications()
            return
        }
        latestAPNSTokenHex = hex
        let waiters = Array(apnsTokenWaiters.values)
        apnsTokenWaiters.removeAll()
        for waiter in waiters {
            waiter.resume(returning: hex)
        }
        Task { @MainActor [weak self] in
            await self?.rotateDueSubscriptions()
        }
    }

    func didFailToRegisterForRemoteNotifications() {
        let waiters = Array(apnsTokenWaiters.values)
        apnsTokenWaiters.removeAll()
        for waiter in waiters {
            waiter.resume(returning: nil)
        }
    }

    func setActiveForegroundPairingId(_ pairingId: String?) {
        activeForegroundPairingId = pairingId?.lowercased()
    }

    func isPairingForegroundActive(_ pairingId: String) -> Bool {
        guard UIApplication.shared.applicationState == .active,
              delegate?.backgroundEngineIsDemoActive(self) != true else {
            return false
        }
        return activeForegroundPairingId == pairingId.lowercased()
    }

    func handleSilentPush(
        userInfo: [AnyHashable: Any],
        completionHandler: @escaping (UIBackgroundFetchResult) -> Void
    ) {
        guard let envelope = ApnsImpEnvelope.parse(userInfo: userInfo),
              envelope.mode == .silent else {
            completionHandler(.noData)
            return
        }
        let env = currentEnvironment()
        Task { @MainActor [weak self] in
            guard let self else {
                completionHandler(.noData)
                return
            }
            let preProfile = try? self.cache.profile(forRouteId: envelope.routeId)
            let skipFullSync = preProfile.map { self.isPairingForegroundActive($0.pairingId) } ?? false
            guard let (pairingId, outcome) = await self.deltaFetcher.fetchForSilentPush(
                envelope: envelope,
                environment: env,
                skipFullPayloadSync: skipFullSync
            ) else {
                completionHandler(.noData)
                return
            }
            switch outcome {
            case let .staged(delta, totalBadge):
                self.applySystemBadge(totalBadge)
                await self.syncBadgesToRegistryAndSystem()
                if let preProfile,
                   preProfile.pairingId == pairingId,
                   self.matchesPairingIdentity(
                       pairingId: pairingId,
                       instanceId: delta.instanceId,
                       principalHash: preProfile.principalHash,
                       deviceId: preProfile.deviceId
                   ) {
                    self.delegate?.backgroundEngine(self, didStageDelta: delta, forPairingId: pairingId)
                }
                completionHandler(.newData)
            case let .notModified(totalBadge):
                self.applySystemBadge(totalBadge)
                completionHandler(.noData)
            case .skipped:
                completionHandler(.noData)
            case let .authFailed(revoked):
                if revoked {
                    await self.handleDetectedRevocation(pairingId: pairingId)
                }
                completionHandler(.noData)
            case .failed:
                completionHandler(.failed)
            }
        }
    }

    func handleBackgroundURLSessionEvents(identifier: String, completionHandler: @escaping () -> Void) {
        if let pairingId = BackgroundOutboxEngine.pairingId(
            fromSessionIdentifier: identifier,
            bundleIdentifier: configuration.bundleIdentifier
        ), cache.isPairingConfirmedAbsent(pairingId) {
            uploadDispatcher.cancelSystemEvents(forIdentifier: identifier, completionHandler: completionHandler)
            let outboxActor = outbox
            Task {
                await outboxActor.wipe(pairingId: pairingId)
            }
            return
        }
        uploadDispatcher.handleSystemEvents(forIdentifier: identifier, completionHandler: completionHandler)
    }

    // MARK: - UNUserNotificationCenterDelegate

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .list, .sound, .badge])
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let userInfo = response.notification.request.content.userInfo
        // Only trust NSE-stamped imp_route once the raw relay `imp` envelope has been stripped.
        let deepLink = userInfo["imp"] == nil ? NotificationDeepLink.parse(userInfo: userInfo) : nil
        Task { @MainActor [weak self] in
            if let self, let deepLink {
                self.enqueueOrDeliverDeepLink(deepLink)
            }
            completionHandler()
        }
    }

    private func enqueueOrDeliverDeepLink(_ deepLink: NotificationDeepLink) {
        if let delegate {
            delegate.backgroundEngine(self, didReceiveDeepLink: deepLink)
        } else {
            if pendingDeepLinks.count >= 8 {
                pendingDeepLinks.removeFirst()
            }
            pendingDeepLinks.append(deepLink)
        }
    }

    // MARK: - Scene Lifecycle & BGTaskScheduler

    func handleSceneDidEnterBackground(environment: NetworkEnvironment) {
        scheduleBackgroundTasks(environment: environment)
        guard let profiles = try? cache.allProfiles(), !profiles.isEmpty else { return }
        activeOutboxFlushTask?.cancel()
        let taskBox = TaskCancelBox()
        let bgGuard = BackgroundFlushToken.begin(on: UIApplication.shared, name: "ImpromptuOutboxFlush") {
            taskBox.cancel()
        }
        let task = Task { @MainActor [weak self] in
            defer { bgGuard.end() }
            guard let self else { return }
            await self.flushAllOutboxes(profiles: profiles)
        }
        taskBox.store(task)
        activeOutboxFlushTask = task
    }

    func handleSceneDidBecomeActive(
        activePairingId: String?,
        activeInstanceId: String?,
        environment: NetworkEnvironment
    ) async {
        await syncBadgesToRegistryAndSystem()
        if let activePairingId,
           let activeInstanceId,
           delegate?.backgroundEngineIsDemoActive(self) != true {
            emitPendingForSlot(pairingId: activePairingId, instanceId: activeInstanceId)
            if let receipts = try? await outbox.peekReceipts(pairingId: activePairingId), !receipts.isEmpty {
                delegate?.backgroundEngine(self, didSettleOutboxReceipts: receipts, forPairingId: activePairingId)
            }
        }
        if environment.isSatisfied, let profiles = try? cache.allProfiles(), !profiles.isEmpty {
            await flushAllOutboxes(profiles: profiles)
            await rotateDueSubscriptions()
        }
    }

    func emitPendingForSlot(pairingId: String, instanceId: String) {
        guard let identity = pairingIdentity(forPairingId: pairingId),
              identity.instanceId == instanceId,
              let deltas = try? cache.peekStagedDeltas(
                  forPairingId: pairingId,
                  expectedInstanceId: instanceId,
                  expectedPrincipalHash: identity.principalHash,
                  expectedDeviceId: identity.deviceId,
                  nowMs: EpochClock.nowMs()
              ) else {
            return
        }
        for delta in deltas {
            delegate?.backgroundEngine(self, didStageDelta: delta, forPairingId: pairingId)
        }
    }

    func scheduleBackgroundTasks(environment: NetworkEnvironment) {
        let profiles = (try? cache.allProfiles()) ?? []
        let scheduler = cache.loadScheduler()
        let now = EpochClock.nowMs()

        if let delay = scheduler.nextAppRefreshDelaySeconds(
            environment: environment,
            activePairingIds: profiles.map(\.pairingId),
            nowMs: now
        ) {
            let req = BGAppRefreshTaskRequest(identifier: appRefreshTaskIdentifier)
            req.earliestBeginDate = Date(timeIntervalSinceNow: delay)
            try? BGTaskScheduler.shared.submit(req)
        } else {
            BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: appRefreshTaskIdentifier)
        }

        if uiBundleChannelConfig.autoCheckEnabled {
            let req = BGProcessingTaskRequest(identifier: bundleProcessingTaskIdentifier)
            req.requiresNetworkConnectivity = true
            req.requiresExternalPower = false
            req.earliestBeginDate = Date(
                timeIntervalSinceNow: Double(ImpromptuConstants.bgBundleProcessingIntervalMs) / 1_000.0
            )
            try? BGTaskScheduler.shared.submit(req)
        } else {
            BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: bundleProcessingTaskIdentifier)
        }
    }

    private func handleAppRefreshTask(_ task: BGAppRefreshTask) {
        let env = currentEnvironment()
        scheduleBackgroundTasks(environment: env)
        let completion = BGTaskCompletionGuard(task)
        let work = Task { @MainActor [weak self] in
            guard let self else {
                completion.finish(success: false)
                return
            }
            let profiles = (try? self.cache.allProfiles()) ?? []
            var hadFailure = false
            for profile in profiles {
                if Task.isCancelled { break }
                let skipFullSync = self.isPairingForegroundActive(profile.pairingId)
                let outcome = await self.deltaFetcher.fetch(
                    pairingId: profile.pairingId,
                    trigger: .appRefresh,
                    environment: env,
                    skipFullPayloadSync: skipFullSync
                )
                switch outcome {
                case let .staged(delta, totalBadge):
                    self.applySystemBadge(totalBadge)
                    if self.matchesPairingIdentity(
                        pairingId: profile.pairingId,
                        instanceId: delta.instanceId,
                        principalHash: profile.principalHash,
                        deviceId: profile.deviceId
                    ) {
                        self.delegate?.backgroundEngine(self, didStageDelta: delta, forPairingId: profile.pairingId)
                    }
                case let .authFailed(revoked) where revoked:
                    await self.handleDetectedRevocation(pairingId: profile.pairingId)
                case .failed:
                    hadFailure = true
                default:
                    break
                }
            }
            if !Task.isCancelled {
                let remaining = (try? self.cache.allProfiles()) ?? []
                await self.flushAllOutboxes(profiles: remaining)
                await self.rotateDueSubscriptions()
                await self.syncBadgesToRegistryAndSystem()
            }
            self.scheduleBackgroundTasks(environment: self.currentEnvironment())
            completion.finish(success: !hadFailure && !Task.isCancelled)
        }
        task.expirationHandler = {
            work.cancel()
            completion.finish(success: false)
        }
    }

    private func handleBundleProcessingTask(_ task: BGProcessingTask) {
        let env = currentEnvironment()
        scheduleBackgroundTasks(environment: env)
        let completion = BGTaskCompletionGuard(task)
        let work = Task { @MainActor [weak self] in
            guard let self else {
                completion.finish(success: false)
                return
            }
            let now = EpochClock.nowMs()
            let allowed = self.cache.loadScheduler().evaluateBundleProcessing(
                environment: env,
                autoCheckEnabled: self.uiBundleChannelConfig.autoCheckEnabled,
                nowMs: now
            )
            var ok = true
            if allowed, !Task.isCancelled {
                let result = await self.uiBundleManager.checkAndApply(
                    manifestURL: self.uiBundleChannelConfig.defaultManifestURL,
                    armBootWatchdog: false,
                    activateImmediately: false
                )
                try? self.cache.mutateScheduler { $0.recordBundleCheck(nowMs: EpochClock.nowMs()) }
                self.delegate?.backgroundEngine(self, didUpdateUIBundle: result.status)
                ok = result.outcome != .rejected
            }
            self.scheduleBackgroundTasks(environment: self.currentEnvironment())
            completion.finish(success: ok && !Task.isCancelled)
        }
        task.expirationHandler = {
            work.cancel()
            completion.finish(success: false)
        }
    }

    // MARK: - Push & Background Bridge Operations

    func pushStatus(forPairingId pairingId: String) async -> PushBridgeStatus {
        let auth = await currentAuthorizationState()
        return await registration.status(
            forPairingId: pairingId,
            authorization: auth,
            isSupported: true,
            isDemo: false
        )
    }

    func setPushMode(pairingId: String, mode: PushMode?) async -> ZoneAPushModeResult {
        guard let coordinator else {
            return ZoneAPushModeResult(
                ok: false,
                status: .unsupported,
                reason: "Background push host is not ready.",
                registry: (try? registryStore.load()) ?? .empty
            )
        }
        let canonical = pairingId.lowercased()
        let gen = bumpPushModeGeneration(canonical)
        activePushModeCount[canonical, default: 0] += 1
        defer {
            let next = (activePushModeCount[canonical] ?? 1) - 1
            if next <= 0 {
                activePushModeCount.removeValue(forKey: canonical)
            } else {
                activePushModeCount[canonical] = next
            }
        }

        let initialReg = await latestRegistry(from: coordinator)
        guard pushModeGenerations[canonical] == gen else {
            return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
        }
        guard let instance = initialReg.instance(forPairingId: canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true) else {
            return ZoneAPushModeResult(ok: false, status: .unsupported, reason: "Paired server not found.", registry: initialReg)
        }

        guard let mode else {
            let meta = await registration.disable(pairingId: canonical, serverURL: serverURL, attemptRemote: true)
            guard pushModeGenerations[canonical] == gen else {
                return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
            }
            _ = try? await coordinator.recordPushRegistration(pairingId: canonical, meta: meta)
            guard pushModeGenerations[canonical] == gen else {
                return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
            }
            let status = await pushStatus(forPairingId: canonical)
            guard pushModeGenerations[canonical] == gen else {
                return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
            }
            let fresh = await latestRegistry(from: coordinator)
            guard pushModeGenerations[canonical] == gen else {
                return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
            }
            delegate?.backgroundEngine(self, didUpdateRegistry: fresh)
            return ZoneAPushModeResult(ok: true, status: status, reason: nil, registry: fresh)
        }

        let granted = await requestNotificationAuthorization()
        guard pushModeGenerations[canonical] == gen else {
            return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
        }
        guard granted else {
            let fresh = await reconcileAbsentPushMeta(pairingId: canonical, gen: gen, coordinator: coordinator)
            return ZoneAPushModeResult(
                ok: false,
                status: .denied,
                reason: "Notifications are blocked in device Settings.",
                registry: fresh
            )
        }
        guard let apnsToken = await awaitAPNSToken() else {
            _ = await reconcileAbsentPushMeta(pairingId: canonical, gen: gen, coordinator: coordinator)
            let status = await pushStatus(forPairingId: canonical)
            return ZoneAPushModeResult(
                ok: false,
                status: status,
                reason: "Could not obtain an APNs device token.",
                registry: await latestRegistry(from: coordinator)
            )
        }
        guard pushModeGenerations[canonical] == gen else {
            return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
        }
        let preEnableReg = await latestRegistry(from: coordinator)
        guard pushModeGenerations[canonical] == gen else {
            return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
        }
        guard let liveInstance = preEnableReg.instance(forPairingId: canonical),
              liveInstance.instanceId == instance.instanceId,
              let liveServerURL = try? NormalizedServerURL.parse(liveInstance.baseURL, requireExplicitScheme: true) else {
            return ZoneAPushModeResult(ok: false, status: .unsupported, reason: "Paired server not found.", registry: preEnableReg)
        }

        let env = PushEnvironment.current()
        do {
            let meta = try await registration.enable(
                pairingId: canonical,
                instance: liveInstance,
                serverURL: liveServerURL,
                mode: mode,
                apnsTokenHex: apnsToken,
                env: env
            )
            guard pushModeGenerations[canonical] == gen else {
                return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
            }
            if let pendingLA = pendingLiveActivityTokens[canonical] {
                try? await registration.updateLiveActivityToken(
                    pairingId: canonical,
                    serverURL: liveServerURL,
                    rawTokenHex: pendingLA,
                    env: env
                )
            }
            guard pushModeGenerations[canonical] == gen else {
                return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
            }
            let updated: InstanceRegistry
            if let saved = try? await coordinator.recordPushRegistration(pairingId: canonical, meta: meta) {
                updated = saved
            } else {
                updated = await latestRegistry(from: coordinator)
            }
            guard pushModeGenerations[canonical] == gen else {
                return await supersededPushModeResult(pairingId: canonical, coordinator: coordinator)
            }
            delegate?.backgroundEngine(self, didUpdateRegistry: updated)
            return ZoneAPushModeResult(ok: true, status: .granted, reason: nil, registry: updated)
        } catch {
            _ = await reconcileAbsentPushMeta(pairingId: canonical, gen: gen, coordinator: coordinator)
            let status = await pushStatus(forPairingId: canonical)
            return ZoneAPushModeResult(
                ok: false,
                status: status,
                reason: "Push registration failed: \(String(describing: error))",
                registry: await latestRegistry(from: coordinator)
            )
        }
    }

    func setBadge(pairingId: String, instanceId: String, count: Int) async -> Bool {
        guard (try? cache.profile(forPairingId: pairingId))?.instanceId == instanceId else {
            return false
        }
        let clamped = min(max(count, 0), ImpromptuConstants.maxBadgeCount)
        guard let total = try? cache.setBadge(
            forPairingId: pairingId,
            badgeCount: clamped,
            unreadCount: clamped,
            nowMs: EpochClock.nowMs(),
            requireProfileInstanceId: instanceId
        ) else {
            return false
        }
        guard (try? cache.profile(forPairingId: pairingId))?.instanceId == instanceId else {
            return false
        }
        applySystemBadge(total)
        if let coordinator,
           let res = try? await coordinator.recordUnreadCount(pairingId: pairingId, count: clamped),
           res.changed {
            delegate?.backgroundEngine(self, didUpdateRegistry: res.registry)
        }
        return true
    }

    func clearBadge(pairingId: String) async -> Bool {
        guard let total = try? cache.clearBadge(forPairingId: pairingId) else {
            return false
        }
        applySystemBadge(total)
        if let coordinator,
           let res = try? await coordinator.recordUnreadCount(pairingId: pairingId, count: 0),
           res.changed {
            delegate?.backgroundEngine(self, didUpdateRegistry: res.registry)
        }
        return true
    }

    func drainStagedDeltas(
        pairingId: String,
        instanceId: String,
        maxReplyBytes: Int = ImpromptuConstants.maxStagedDeltaReplyBytes
    ) -> [StagedDeltaRecord] {
        guard let identity = pairingIdentity(forPairingId: pairingId),
              identity.instanceId == instanceId else {
            return []
        }
        return (try? cache.drainStagedDeltas(
            forPairingId: pairingId,
            expectedInstanceId: instanceId,
            expectedPrincipalHash: identity.principalHash,
            expectedDeviceId: identity.deviceId,
            maxReplyBytes: maxReplyBytes,
            nowMs: EpochClock.nowMs()
        )) ?? []
    }

    func clearStagedDeltas(pairingId: String, storeId: String? = nil) async {
        guard let storeId else {
            try? cache.clearStagedDeltas(forPairingId: pairingId, resetCursor: false)
            return
        }
        guard Identifiers.isValidSpaceId(storeId),
              let canonical = Identifiers.parsePairingId(pairingId)?.canonical else {
            return
        }
        try? cache.clearStagedDeltas(forPairingId: canonical, storeId: storeId, resetCursor: true)
        pendingDeepLinks.removeAll { $0.pairingId == canonical && $0.route.store == storeId }
        removeDeliveredNotifications(forPairingId: canonical, storeId: storeId)
        if storeId != "default" && storeId != "personal" {
            await outbox.wipe(pairingId: canonical, storeId: storeId)
        }
    }

    func handoffOutbox(pairingId: String, instanceId: String, items: [BackgroundOutboxHandoff]) async -> Bool {
        guard !items.isEmpty,
              let creds = try? credentialStore.load(pairingId: pairingId),
              creds.instanceId == instanceId else {
            return false
        }
        let ph = PrincipalHash.compute(creds.principal)
        do {
            let result = try await outbox.handoff(
                pairingId: pairingId,
                items: items,
                instanceId: instanceId,
                principalHash: ph
            )
            if result.shouldFlush,
               UIApplication.shared.applicationState == .background,
               let profile = try? cache.profile(forPairingId: pairingId) {
                let taskBox = TaskCancelBox()
                let bgGuard = BackgroundFlushToken.begin(on: UIApplication.shared, name: "ImpromptuOutboxHandoff") {
                    taskBox.cancel()
                }
                let task = Task { @MainActor [weak self] in
                    defer { bgGuard.end() }
                    await self?.flushAllOutboxes(profiles: [profile])
                }
                taskBox.store(task)
            }
            return result.acceptedAll
        } catch {
            return false
        }
    }

    func drainOutboxReceipts(
        pairingId: String,
        maxReplyBytes: Int = ImpromptuConstants.maxEnvelopeBytes
    ) async -> [BackgroundOutboxReceipt] {
        (try? await outbox.drainReceipts(pairingId: pairingId, maxReplyBytes: maxReplyBytes)) ?? []
    }

    func handleDisconnect(
        pairingId: String,
        serverURL: NormalizedServerURL?,
        credentials: PairingCredentials?,
        attemptRemote: Bool
    ) async {
        let canonical = pairingId.lowercased()
        bumpPushModeGeneration(canonical)
        pendingLiveActivityTokens.removeValue(forKey: canonical)
        await outbox.wipe(pairingId: canonical)
        let result = await registration.disconnectAndWipe(
            pairingId: canonical,
            serverURL: serverURL,
            credentials: credentials,
            attemptRemote: attemptRemote
        )
        await liveActivityManager?.clearPushToken(forPairingId: canonical)
        removeDeliveredNotifications(forPairingId: canonical)
        applySystemBadge(result.remainingTotalBadge)
        scheduleBackgroundTasks(environment: currentEnvironment())
    }

    func handleAuthExpiry(pairingId: String) async {
        let canonical = pairingId.lowercased()
        bumpPushModeGeneration(canonical)
        await tokenProvider.cancel(pairingId: canonical)
        await outbox.cancelInFlight(pairingId: canonical)
        try? cache.clearStagedDeltas(forPairingId: canonical, resetCursor: false)
        if let total = try? cache.clearBadge(forPairingId: canonical) {
            applySystemBadge(total)
        }
    }

    func handleDeviceChanged(pairingId: String) async {
        let canonical = pairingId.lowercased()
        bumpPushModeGeneration(canonical)
        pendingLiveActivityTokens.removeValue(forKey: canonical)
        await outbox.cancelInFlight(pairingId: canonical)
        try? cache.clearStagedDeltas(forPairingId: canonical, resetCursor: true)
        _ = await registration.disable(pairingId: canonical, serverURL: nil, attemptRemote: true)
        await liveActivityManager?.clearPushToken(forPairingId: canonical)
    }

    private func handleDetectedRevocation(pairingId: String) async {
        let canonical = pairingId.lowercased()
        await handleDisconnect(pairingId: canonical, serverURL: nil, credentials: nil, attemptRemote: true)
        if let delegate {
            delegate.backgroundEngine(self, didDetectRevocation: canonical)
            return
        }
        // Headless launch: stop background re-polling until foreground attach completes the wipe.
        pendingRevocations.insert(canonical)
        if var creds = try? credentialStore.load(pairingId: canonical) {
            creds.accessToken = ""
            creds.refreshToken = ""
            creds.requiresRepair = true
            try? credentialStore.save(creds)
        }
        if var latest = try? registryStore.load(),
           latest.updateInstance(pairingId: canonical, { inst in
               inst.offlineShell = nil
               inst.push = PushRegistrationMeta()
               inst.unreadCount = 0
               inst.queuedOutboxCount = 0
           }) {
            try? registryStore.save(latest)
        }
    }

    // MARK: - Live Activity Push Tokens

    private func handleLiveActivityPushTokenEvent(_ event: LiveActivityPushTokenEvent) async {
        switch event {
        case let .updated(pairingId, _, tokenHex):
            guard let pairingId else { return }
            let canonical = pairingId.lowercased()
            pendingLiveActivityTokens[canonical] = tokenHex
            guard let profile = try? cache.profile(forPairingId: canonical),
                  profile.pushEnabled,
                  let serverURL = try? NormalizedServerURL.parse(profile.baseURL, requireExplicitScheme: true) else {
                return
            }
            try? await registration.updateLiveActivityToken(
                pairingId: canonical,
                serverURL: serverURL,
                rawTokenHex: tokenHex,
                env: PushEnvironment.current()
            )
        case let .cleared(pairingId, _):
            guard let pairingId else { return }
            let canonical = pairingId.lowercased()
            pendingLiveActivityTokens.removeValue(forKey: canonical)
            guard let profile = try? cache.profile(forPairingId: canonical),
                  profile.pushEnabled,
                  let serverURL = try? NormalizedServerURL.parse(profile.baseURL, requireExplicitScheme: true) else {
                return
            }
            try? await registration.updateLiveActivityToken(
                pairingId: canonical,
                serverURL: serverURL,
                rawTokenHex: nil,
                env: PushEnvironment.current()
            )
        }
    }

    // MARK: - Private helpers

    private func flushAllOutboxes(profiles: [PairingBackgroundProfile]) async {
        for profile in profiles {
            if Task.isCancelled { break }
            guard await outbox.pendingCount(pairingId: profile.pairingId) > 0,
                  let serverURL = try? NormalizedServerURL.parse(profile.baseURL, requireExplicitScheme: true) else {
                continue
            }
            let registryFallback: String? = (try? registryStore.load())?
                .instance(forPairingId: profile.pairingId)
                .flatMap { $0.handshake.storeApiPrefix ?? ($0.handshake.role == "store" ? StoreHttpProtocol.apiPrefix : nil) }
            let apiPrefix = profile.storeApiPrefix ?? registryFallback ?? "/api"
            let receipts = await outbox.flush(
                pairingId: profile.pairingId,
                serverURL: serverURL,
                expectedInstanceId: profile.instanceId,
                apiPrefix: apiPrefix
            )
            if !receipts.isEmpty {
                delegate?.backgroundEngine(self, didSettleOutboxReceipts: receipts, forPairingId: profile.pairingId)
            }
        }
    }

    @discardableResult
    private func bumpPushModeGeneration(_ canonical: String) -> UInt64 {
        let next = pushModeGenerations[canonical, default: 0] &+ 1
        pushModeGenerations[canonical] = next
        return next
    }

    private func latestRegistry(from coordinator: PairingCoordinator) async -> InstanceRegistry {
        (try? await coordinator.currentRegistry()) ?? (try? registryStore.load()) ?? .empty
    }

    private func supersededPushModeResult(
        pairingId: String,
        coordinator: PairingCoordinator
    ) async -> ZoneAPushModeResult {
        let status = await pushStatus(forPairingId: pairingId)
        return ZoneAPushModeResult(
            ok: false,
            status: status,
            reason: "Push registration was superseded.",
            registry: await latestRegistry(from: coordinator)
        )
    }

    private func reconcileAbsentPushMeta(
        pairingId canonical: String,
        gen: UInt64,
        coordinator: PairingCoordinator
    ) async -> InstanceRegistry {
        let fresh = await latestRegistry(from: coordinator)
        guard pushModeGenerations[canonical] == gen,
              fresh.instance(forPairingId: canonical)?.push.enabled == true,
              isPushCredentialConfirmedAbsent(canonical),
              let cleared = try? await coordinator.recordPushRegistration(
                  pairingId: canonical,
                  meta: PushRegistrationMeta()
              ) else {
            return fresh
        }
        if pushModeGenerations[canonical] == gen {
            delegate?.backgroundEngine(self, didUpdateRegistry: cleared)
        }
        return cleared
    }

    private func isPushCredentialConfirmedAbsent(_ pairingId: String) -> Bool {
        do {
            return try pushStore.load(pairingId: pairingId) == nil
        } catch {
            return false
        }
    }

    private func rotateDueSubscriptions() async {
        guard !isRotatingSubscriptions,
              let apnsToken = latestAPNSTokenHex,
              let registry = try? registryStore.load() else {
            return
        }
        isRotatingSubscriptions = true
        defer { isRotatingSubscriptions = false }
        let env = PushEnvironment.current()
        for inst in registry.instances {
            if Task.isCancelled { break }
            let canonical = inst.pairingId.lowercased()
            guard (activePushModeCount[canonical] ?? 0) == 0 else { continue }
            let gen = pushModeGenerations[canonical, default: 0]
            guard let creds = try? credentialStore.load(pairingId: canonical),
                  !creds.requiresRepair,
                  creds.instanceId == inst.instanceId,
                  let serverURL = try? NormalizedServerURL.parse(inst.baseURL, requireExplicitScheme: true),
                  let rotated = try? await registration.rotateIfNeeded(
                      pairingId: canonical,
                      instance: inst,
                      serverURL: serverURL,
                      apnsTokenHex: apnsToken,
                      env: env,
                      expectedDeviceId: creds.deviceId
                  ) else {
                continue
            }
            guard pushModeGenerations[canonical, default: 0] == gen else { continue }
            if let coordinator {
                if let updated = try? await coordinator.recordPushRegistration(pairingId: canonical, meta: rotated),
                   pushModeGenerations[canonical, default: 0] == gen {
                    delegate?.backgroundEngine(self, didUpdateRegistry: updated)
                }
            } else if var latest = try? registryStore.load(),
                      latest.updateInstance(pairingId: canonical, { $0.push = rotated }) {
                try? registryStore.save(latest)
            }
        }
    }

    private func syncBadgesToRegistryAndSystem() async {
        let badges = (try? cache.badgeSnapshot()) ?? [:]
        applySystemBadge((try? cache.totalBadgeCount()) ?? 0)
        if let coordinator,
           let res = try? await coordinator.syncUnreadCounts(badges),
           res.changed {
            delegate?.backgroundEngine(self, didUpdateRegistry: res.registry)
        }
    }

    private func applySystemBadge(_ count: Int) {
        let clamped = min(max(count, 0), ImpromptuConstants.maxBadgeCount)
        UNUserNotificationCenter.current().setBadgeCount(clamped) { _ in }
    }

    private func removeDeliveredNotifications(forPairingId pairingId: String, storeId: String? = nil) {
        UNUserNotificationCenter.current().getDeliveredNotifications { notifications in
            let ids = notifications.compactMap { note -> String? in
                let info = note.request.content.userInfo
                if let link = NotificationDeepLink.parse(userInfo: info),
                   link.pairingId == pairingId,
                   storeId == nil || link.route.store == storeId {
                    return note.request.identifier
                }
                return nil
            }
            if !ids.isEmpty {
                UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: ids)
            }
        }
    }

    private struct ActivePairingIdentity {
        let instanceId: String
        let principalHash: String
        let deviceId: String
    }

    private func pairingIdentity(forPairingId pairingId: String) -> ActivePairingIdentity? {
        guard let creds = try? credentialStore.load(pairingId: pairingId),
              !creds.requiresRepair,
              !creds.deviceId.isEmpty else {
            return nil
        }
        return ActivePairingIdentity(
            instanceId: creds.instanceId,
            principalHash: PrincipalHash.compute(creds.principal),
            deviceId: creds.deviceId
        )
    }

    private func matchesPairingIdentity(
        pairingId: String,
        instanceId: String,
        principalHash: String,
        deviceId: String
    ) -> Bool {
        guard let current = pairingIdentity(forPairingId: pairingId) else {
            return false
        }
        return current.instanceId == instanceId
            && current.principalHash == principalHash
            && current.deviceId == deviceId
    }

    private func currentEnvironment() -> NetworkEnvironment {
        if let delegate {
            return delegate.backgroundEngineCurrentEnvironment(self)
        }
        return networkMonitor.snapshot()
    }

    private func currentAuthorizationState() async -> PushAuthorizationState {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        switch settings.authorizationStatus {
        case .authorized, .provisional, .ephemeral:
            return .authorized
        case .denied:
            return .denied
        case .notDetermined:
            return .notDetermined
        @unknown default:
            return .notDetermined
        }
    }

    private func requestNotificationAuthorization() async -> Bool {
        let current = await currentAuthorizationState()
        if current == .authorized { return true }
        if current == .denied { return false }
        return (try? await UNUserNotificationCenter.current().requestAuthorization(
            options: [.alert, .badge, .sound]
        )) ?? false
    }

    private func awaitAPNSToken() async -> String? {
        if let latestAPNSTokenHex {
            return latestAPNSTokenHex
        }
        let waiterId = UUID()
        let timeout = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 10_000_000_000)
            guard let self, let waiter = self.apnsTokenWaiters.removeValue(forKey: waiterId) else { return }
            waiter.resume(returning: nil)
        }
        defer { timeout.cancel() }
        return await withCheckedContinuation { continuation in
            apnsTokenWaiters[waiterId] = continuation
            UIApplication.shared.registerForRemoteNotifications()
        }
    }
}

private final class TaskCancelBox: @unchecked Sendable {
    private let lock = NSLock()
    private var task: Task<Void, Never>?
    private var cancelled = false

    func store(_ task: Task<Void, Never>) {
        lock.lock()
        let shouldCancel = cancelled
        if !cancelled { self.task = task }
        lock.unlock()
        if shouldCancel { task.cancel() }
    }

    func cancel() {
        lock.lock()
        cancelled = true
        let active = task
        task = nil
        lock.unlock()
        active?.cancel()
    }
}
