import Foundation
import ImpromptuIOSCore
import UIKit

/// Runtime configuration resolved from `Info.plist` (populated via `Config/Signing.xcconfig`).
struct AppConfiguration: Sendable {
    let bundleIdentifier: String
    let appGroupIdentifier: String
    let keychainService: String
    let appVersion: String

    static func current(bundle: Bundle = .main) -> AppConfiguration {
        let bundleId = nonEmpty(bundle.bundleIdentifier) ?? ImpromptuConstants.defaultBundleIdentifier
        let appGroup = nonEmpty(bundle.object(forInfoDictionaryKey: "IMPAppGroupIdentifier") as? String)
            ?? ImpromptuConstants.defaultAppGroupIdentifier
        let keychainService = nonEmpty(bundle.object(forInfoDictionaryKey: "IMPKeychainService") as? String)
            ?? "\(bundleId).pairing.v1"
        let version = nonEmpty(bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)
            ?? ImpromptuConstants.defaultAppVersion
        return AppConfiguration(
            bundleIdentifier: bundleId,
            appGroupIdentifier: appGroup,
            keychainService: keychainService,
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
        true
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
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private var rootViewController: RootViewController?

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else { return }
        let root = RootViewController(configuration: AppConfiguration.current())
        let window = UIWindow(windowScene: windowScene)
        window.rootViewController = root
        window.makeKeyAndVisible()
        self.window = window
        self.rootViewController = root

        for context in connectionOptions.urlContexts {
            root.handleIncomingURL(context.url)
        }
    }

    func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
        for context in URLContexts {
            rootViewController?.handleIncomingURL(context.url)
        }
    }

    func sceneDidBecomeActive(_ scene: UIScene) {
        rootViewController?.handleSceneDidBecomeActive()
    }

    func sceneDidEnterBackground(_ scene: UIScene) {
        rootViewController?.handleSceneDidEnterBackground()
    }
}
