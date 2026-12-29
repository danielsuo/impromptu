import Foundation
import ImpromptuIOSCore
import UIKit

/// Runtime configuration resolved from `Info.plist` (populated via `Config/Signing.xcconfig`).
struct AppConfiguration: Sendable {
    let bundleIdentifier: String
    let appGroupIdentifier: String
    let keychainService: String
    let pushKeychainService: String
    let pushRelayURL: String
    let appVersion: String

    static func current(bundle: Bundle = .main) -> AppConfiguration {
        let bundleId = nonEmpty(bundle.bundleIdentifier) ?? ImpromptuConstants.defaultBundleIdentifier
        let appGroupId = nonEmpty(bundle.object(forInfoDictionaryKey: ImpromptuConstants.appGroupInfoPlistKey) as? String)
            ?? "group.\(bundleId)"
        let keychainService = nonEmpty(bundle.object(forInfoDictionaryKey: ImpromptuConstants.keychainServiceInfoPlistKey) as? String)
            ?? "\(bundleId).pairing.v1"
        let pushKeychainService = nonEmpty(bundle.object(forInfoDictionaryKey: ImpromptuConstants.pushKeychainServiceInfoPlistKey) as? String)
            ?? "\(bundleId).push.v1"
        let pushRelayURL = PushRelayURL.resolveConfigured(
            bundle.object(forInfoDictionaryKey: ImpromptuConstants.pushRelayURLInfoPlistKey) as? String
        )
        let version = nonEmpty(bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)
            ?? ImpromptuConstants.defaultAppVersion
        return AppConfiguration(
            bundleIdentifier: bundleId,
            appGroupIdentifier: appGroupId,
            keychainService: keychainService,
            pushKeychainService: pushKeychainService,
            pushRelayURL: pushRelayURL,
            appVersion: version
        )
    }

    private static func nonEmpty(_ raw: String?) -> String? {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty,
              !trimmed.hasPrefix("$(") else {
            return nil
        }
        return trimmed
    }
}

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        BackgroundEngineController.shared.registerBackgroundTasks()
        return true
    }

    func application(
        _ application: UIApplication,
        didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
    ) {
        BackgroundEngineController.shared.didRegisterForRemoteNotifications(deviceToken: deviceToken)
    }

    func application(
        _ application: UIApplication,
        didFailToRegisterForRemoteNotificationsWithError error: Error
    ) {
        _ = error
        BackgroundEngineController.shared.didFailToRegisterForRemoteNotifications()
    }

    func application(
        _ application: UIApplication,
        didReceiveRemoteNotification userInfo: [AnyHashable: Any],
        fetchCompletionHandler completionHandler: @escaping (UIBackgroundFetchResult) -> Void
    ) {
        BackgroundEngineController.shared.handleSilentPush(
            userInfo: userInfo,
            completionHandler: completionHandler
        )
    }

    func application(
        _ application: UIApplication,
        handleEventsForBackgroundURLSession identifier: String,
        completionHandler: @escaping () -> Void
    ) {
        BackgroundEngineController.shared.handleBackgroundURLSessionEvents(
            identifier: identifier,
            completionHandler: completionHandler
        )
    }

    func application(
        _ application: UIApplication,
        configurationForConnecting connectingSceneSession: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: "Default Configuration", sessionRole: connectingSceneSession.role)
        config.delegateClass = SceneDelegate.self
        return config
    }

    func application(
        _ app: UIApplication,
        open url: URL,
        options: [UIApplication.OpenURLOptionsKey: Any] = [:]
    ) -> Bool {
        guard SceneDelegate.isImpromptuScheme(url) else { return false }
        let scenes = app.connectedScenes.compactMap { $0 as? UIWindowScene }
        let targetScene = scenes.first(where: { $0.activationState == .foregroundActive })
            ?? scenes.first(where: { $0.activationState == .foregroundInactive })
            ?? scenes.first
        guard let delegate = targetScene?.delegate as? SceneDelegate else {
            return false
        }
        return delegate.routeIncomingURL(url)
    }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private var rootViewController: RootViewController?

    nonisolated static func isImpromptuScheme(_ url: URL) -> Bool {
        url.scheme?.caseInsensitiveCompare(ImpromptuConstants.urlScheme) == .orderedSame
    }

    @discardableResult
    func routeIncomingURL(_ url: URL) -> Bool {
        guard Self.isImpromptuScheme(url), let rootViewController else {
            return false
        }
        return rootViewController.handleIncomingURL(url)
    }

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else { return }
        let root = RootViewController(configuration: AppConfiguration.current())
        let window = UIWindow(windowScene: windowScene)
        window.backgroundColor = UIColor(named: "LaunchBackground") ?? .systemBackground
        window.rootViewController = root
        window.makeKeyAndVisible()
        window.overrideUserInterfaceStyle = root.overrideUserInterfaceStyle
        self.window = window
        self.rootViewController = root

        for context in connectionOptions.urlContexts {
            routeIncomingURL(context.url)
        }
    }

    func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
        for context in URLContexts {
            routeIncomingURL(context.url)
        }
    }

    func sceneDidBecomeActive(_ scene: UIScene) {
        rootViewController?.handleSceneDidBecomeActive()
    }

    func sceneDidEnterBackground(_ scene: UIScene) {
        rootViewController?.handleSceneDidEnterBackground()
    }

    func sceneDidDisconnect(_ scene: UIScene) {
        rootViewController?.handleSceneDidDisconnect()
    }
}
