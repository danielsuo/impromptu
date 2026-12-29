import Foundation
import ImpromptuIOSCore
import UserNotifications

/// Lightweight Notification Service Extension (links only `ImpromptuIOSCore`,
/// never the embedded Rust demo runtime) for RFC 9180 HPKE E2EE decryption,
/// constant-time `sender_tag` checks, BFU fallback, and bounded `wake` delta pulls.
final class NotificationService: UNNotificationServiceExtension, @unchecked Sendable {
    private let lock = NSLock()
    private var contentHandler: ((UNNotificationContent) -> Void)?
    private var bestAttemptContent: UNMutableNotificationContent?
    private var activeTask: Task<Void, Never>?

    override func didReceive(
        _ request: UNNotificationRequest,
        withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        let base = (request.content.mutableCopy() as? UNMutableNotificationContent)
            ?? UNMutableNotificationContent()
        Self.apply(.genericFallback(.fallbackInvalidEnvelope), to: base)

        guard let envelope = ApnsImpEnvelope.parse(userInfo: request.content.userInfo),
              envelope.mode == .e2ee || envelope.mode == .wake else {
            contentHandler(base)
            return
        }

        lock.lock()
        self.contentHandler = contentHandler
        self.bestAttemptContent = base
        self.activeTask?.cancel()
        self.activeTask = nil
        lock.unlock()

        let config = Self.resolveConfiguration()
        let containerURL = AppGroupDeltaCache.resolveContainerURL(
            appGroupIdentifier: config.appGroupIdentifier
        )
        let cache = AppGroupDeltaCache(rootURL: containerURL)
        let credentialStore = KeychainCredentialStore(
            service: config.keychainService,
            accessGroup: config.appGroupIdentifier,
            migrateLegacyDefaultGroup: false
        )
        let pushStore = KeychainPushCredentialStore(
            service: config.pushKeychainService,
            accessGroup: config.appGroupIdentifier
        )
        let transport = URLSessionHTTPTransport()
        let apiClient = ImpromptuAPIClient(transport: transport, appVersion: config.appVersion)
        let tokenProvider = CredentialStoreBearerProvider(
            credentialStore: credentialStore,
            apiClient: apiClient,
            refreshTimeoutSeconds: ImpromptuConstants.nseDeltaTimeoutSeconds,
            cache: cache
        )
        let fetcher = BackgroundDeltaFetcher(
            transport: transport,
            tokenProvider: tokenProvider,
            cache: cache
        )
        let processor = NotificationServiceProcessor(
            pushStore: pushStore,
            cache: cache,
            deltaFetcher: fetcher
        )
        let environment = Self.currentEnvironment(containerURL: containerURL)

        let task = Task.detached(priority: .userInitiated) { [weak self] in
            let rendered = await processor.process(
                envelope: envelope,
                environment: environment,
                onBestAttempt: { [weak self] interim in
                    guard !Task.isCancelled else { return }
                    self?.updateBestAttempt(interim)
                }
            )
            guard !Task.isCancelled else { return }
            self?.complete(with: rendered)
        }
        lock.lock()
        if self.contentHandler != nil {
            self.activeTask = task
            lock.unlock()
        } else {
            lock.unlock()
            task.cancel()
        }
    }

    override func serviceExtensionTimeWillExpire() {
        lock.lock()
        let task = activeTask
        activeTask = nil
        let handler = contentHandler
        contentHandler = nil
        let content = bestAttemptContent
        bestAttemptContent = nil
        lock.unlock()

        task?.cancel()
        if let handler {
            let fallback = content ?? {
                let c = UNMutableNotificationContent()
                Self.apply(.genericFallback(.fallbackInvalidEnvelope), to: c)
                return c
            }()
            handler(fallback)
        }
    }

    private func updateBestAttempt(_ rendered: RenderedNotification) {
        lock.lock()
        if let content = bestAttemptContent {
            Self.apply(rendered, to: content)
        }
        lock.unlock()
    }

    private func complete(with rendered: RenderedNotification) {
        lock.lock()
        let handler = contentHandler
        contentHandler = nil
        let content = bestAttemptContent ?? UNMutableNotificationContent()
        bestAttemptContent = nil
        activeTask = nil
        Self.apply(rendered, to: content)
        lock.unlock()

        handler?(content)
    }

    private static func apply(_ rendered: RenderedNotification, to content: UNMutableNotificationContent) {
        content.title = rendered.title
        content.subtitle = rendered.subtitle
        content.body = rendered.body
        content.threadIdentifier = rendered.threadIdentifier
        if let badge = rendered.badge {
            content.badge = NSNumber(value: badge)
        } else {
            content.badge = nil
        }
        // Strip raw relay envelopes and any pre-existing untrusted route keys.
        var info = content.userInfo
        info.removeValue(forKey: "imp")
        info.removeValue(forKey: NotificationDeepLink.userInfoKey)
        if let deepLink = rendered.deepLink {
            info[NotificationDeepLink.userInfoKey] = deepLink.toUserInfo()
        }
        content.userInfo = info
    }

    private struct ExtensionConfig: Sendable {
        let appGroupIdentifier: String
        let keychainService: String
        let pushKeychainService: String
        let appVersion: String
    }

    private static func resolveConfiguration(bundle: Bundle = .main) -> ExtensionConfig {
        func read(_ key: String) -> String? {
            guard let raw = bundle.object(forInfoDictionaryKey: key) as? String else { return nil }
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, !trimmed.hasPrefix("$(") else { return nil }
            return trimmed
        }
        return ExtensionConfig(
            appGroupIdentifier: read(ImpromptuConstants.appGroupInfoPlistKey)
                ?? ImpromptuConstants.defaultAppGroupIdentifier,
            keychainService: read(ImpromptuConstants.keychainServiceInfoPlistKey)
                ?? ImpromptuConstants.keychainService,
            pushKeychainService: read(ImpromptuConstants.pushKeychainServiceInfoPlistKey)
                ?? ImpromptuConstants.pushKeychainService,
            appVersion: read("CFBundleShortVersionString")
                ?? ImpromptuConstants.defaultAppVersion
        )
    }

    private static func currentEnvironment(containerURL: URL) -> NetworkEnvironment {
        let available = (try? containerURL.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]))?
            .volumeAvailableCapacityForImportantUsage
        return NetworkEnvironment(
            isSatisfied: true,
            isExpensive: false,
            isConstrained: false,
            availableStorageBytes: available,
            isLowPowerMode: ProcessInfo.processInfo.isLowPowerModeEnabled
        )
    }
}
