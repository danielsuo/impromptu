import AuthenticationServices
import CryptoKit
import Foundation
import ImpromptuIOSCore
import Security
import UIKit
import WebKit

/// Handles OIDC Authorization Code + PKCE via `ASWebAuthenticationSession` and
/// bridge-less front-door proxy SSO sheets backed by a pairing's isolated
/// `WKWebsiteDataStore(forIdentifier:)` (`specs/mobile-native.md` §4.3).
@MainActor
final class SSOAuthController: NSObject, ASWebAuthenticationPresentationContextProviding {
    private static let redirectURI = "impromptu://auth/callback"
    private weak var presenter: UIViewController?
    private var activeSession: ASWebAuthenticationSession?

    init(presenter: UIViewController) {
        self.presenter = presenter
        super.init()
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        presenter?.view.window ?? ASPresentationAnchor()
    }

    func openSSO(
        serverURL: NormalizedServerURL,
        pairingId: String?,
        oidc: Bool,
        coordinator: PairingCoordinator
    ) async -> Bool {
        if oidc {
            return await runOIDCPKCE(serverURL: serverURL, pairingId: pairingId, coordinator: coordinator)
        }
        if let pairingId, let parsed = Identifiers.parsePairingId(pairingId) {
            return await presentBridgelessProxySheet(serverURL: serverURL, pairingUUID: parsed.uuid)
        }
        guard let startURL = serverURL.onlineEntryURL() else { return false }
        let callback = await startWebAuthSession(url: startURL, prefersEphemeral: false)
        return callback != nil
    }

    private func runOIDCPKCE(
        serverURL: NormalizedServerURL,
        pairingId: String?,
        coordinator: PairingCoordinator
    ) async -> Bool {
        guard let verifier = Self.randomBase64URL(byteCount: 32),
              let state = Self.randomBase64URL(byteCount: 24) else {
            return false
        }
        let challenge = Self.sha256Base64URL(verifier)

        var expectedInstanceId: String?
        if let pairingId,
           let reg = try? await coordinator.currentRegistry(),
           let inst = reg.instance(forPairingId: pairingId) {
            expectedInstanceId = inst.instanceId
        }
        let probe = await coordinator.probeServer(rawBaseURL: serverURL.baseURLString)
        guard case let .ok(_, handshake) = probe else {
            return false
        }
        if let expectedInstanceId, handshake.instanceId != expectedInstanceId {
            return false
        }
        guard handshake.compatibility.isCompatible,
              handshake.authModes.contains("oidc"),
              let rawEndpoint = handshake.oidc?["authorization_endpoint"]?.stringValue,
              let baseAuthURL = Self.resolveOIDCAuthorizationURL(rawEndpoint, serverURL: serverURL) else {
            return false
        }
        let discoveredHandshake = handshake
        expectedInstanceId = handshake.instanceId
        guard var components = URLComponents(url: baseAuthURL, resolvingAgainstBaseURL: false) else {
            return false
        }
        var items = components.queryItems ?? []
        items.append(contentsOf: [
            URLQueryItem(name: "response_type", value: "code"),
            URLQueryItem(name: "redirect_uri", value: Self.redirectURI),
            URLQueryItem(name: "code_challenge", value: challenge),
            URLQueryItem(name: "code_challenge_method", value: "S256"),
            URLQueryItem(name: "state", value: state),
        ])
        if let clientId = handshake.oidc?["client_id"]?.stringValue,
           !clientId.isEmpty {
            items.append(URLQueryItem(name: "client_id", value: clientId))
        }
        components.queryItems = items
        guard let authURL = components.url,
              let callbackURL = await startWebAuthSession(url: authURL, prefersEphemeral: false),
              case let .authCallback(code, returnedState, authErr) = try? ImpromptuURI.parse(callbackURL.absoluteString),
              authErr == nil,
              returnedState == state,
              let code, !code.isEmpty else {
            return false
        }

        let targetPairingId = pairingId ?? UUID().uuidString.lowercased()
        let proxy = await coordinator.proxyHeaders(forPairingId: targetPairingId, serverURL: serverURL)
        do {
            let pair = try await coordinator.apiClient.exchangeOIDCCode(
                serverURL: serverURL,
                expectedInstanceId: expectedInstanceId,
                code: code,
                codeVerifier: verifier,
                redirectURI: Self.redirectURI,
                deviceLabel: UIDevice.current.name,
                proxyHeaders: proxy,
                storeMountPrefix: discoveredHandshake.storeMountPrefix
            )
            try await coordinator.storeOIDCTokens(
                pairingId: targetPairingId,
                serverURL: serverURL,
                pair: pair,
                handshake: discoveredHandshake
            )
            return true
        } catch {
            return false
        }
    }

    private static func resolveOIDCAuthorizationURL(_ raw: String, serverURL: NormalizedServerURL) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("/"), !trimmed.hasPrefix("//") {
            return NormalizedServerURL.validateExternalURL("\(serverURL.origin.serialized)\(trimmed)")
        }
        return NormalizedServerURL.validateExternalURL(trimmed)
    }

    private func startWebAuthSession(url: URL, prefersEphemeral: Bool) async -> URL? {
        activeSession?.cancel()
        return await withCheckedContinuation { continuation in
            var resumed = false
            let finish: (URL?) -> Void = { [weak self] result in
                guard !resumed else { return }
                resumed = true
                self?.activeSession = nil
                continuation.resume(returning: result)
            }
            let session = ASWebAuthenticationSession(
                url: url,
                callback: .customScheme(ImpromptuConstants.urlScheme)
            ) { callbackURL, error in
                let result = error == nil ? callbackURL : nil
                if Thread.isMainThread {
                    finish(result)
                } else {
                    DispatchQueue.main.async { finish(result) }
                }
            }
            session.presentationContextProvider = self
            session.prefersEphemeralWebBrowserSession = prefersEphemeral
            self.activeSession = session
            if !session.start() {
                finish(nil)
            }
        }
    }

    private func presentBridgelessProxySheet(serverURL: NormalizedServerURL, pairingUUID: UUID) async -> Bool {
        guard let presenter, let startURL = serverURL.onlineEntryURL() else { return false }
        return await withCheckedContinuation { continuation in
            let sheet = BridgelessProxySSOViewController(
                startURL: startURL,
                serverURL: serverURL,
                pairingUUID: pairingUUID
            ) { completed in
                continuation.resume(returning: completed)
            }
            let nav = UINavigationController(rootViewController: sheet)
            nav.modalPresentationStyle = .pageSheet
            presenter.present(nav, animated: true)
        }
    }

    private static func randomBase64URL(byteCount: Int) -> String? {
        var bytes = [UInt8](repeating: 0, count: byteCount)
        guard SecRandomCopyBytes(kSecRandomDefault, byteCount, &bytes) == errSecSuccess else {
            return nil
        }
        return base64URL(Data(bytes))
    }

    private static func sha256Base64URL(_ input: String) -> String {
        let digest = SHA256.hash(data: Data(input.utf8))
        return base64URL(Data(digest))
    }

    private static func base64URL(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }
}

/// Strictly bridge-less `WKWebView` sheet (zero `ImpHost`, zero `impZoneA`, zero `WKUserScript`)
/// so front-door proxy SSO cookies land inside the pairing's `WKWebsiteDataStore` (§4.3).
private final class BridgelessProxySSOViewController: UIViewController, WKNavigationDelegate {
    private let startURL: URL
    private let serverURL: NormalizedServerURL
    private let pairingUUID: UUID
    private var webView: WKWebView?
    private var completion: ((Bool) -> Void)?
    private var finished = false
    private var visitedExternalIdP = false

    init(
        startURL: URL,
        serverURL: NormalizedServerURL,
        pairingUUID: UUID,
        completion: @escaping (Bool) -> Void
    ) {
        self.startURL = startURL
        self.serverURL = serverURL
        self.pairingUUID = pairingUUID
        self.completion = completion
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) {
        nil
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        title = serverURL.origin.host
        view.backgroundColor = UIColor(named: "LaunchBackground") ?? .systemBackground
        navigationItem.leftBarButtonItem = UIBarButtonItem(
            barButtonSystemItem: .cancel,
            target: self,
            action: #selector(didTapCancel)
        )
        navigationItem.rightBarButtonItem = UIBarButtonItem(
            barButtonSystemItem: .done,
            target: self,
            action: #selector(didTapDone)
        )

        let config = WKWebViewConfiguration()
        config.websiteDataStore = WKWebsiteDataStore(forIdentifier: pairingUUID)
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        // Intentionally zero user scripts and zero script message handlers.
        let wv = WKWebView(frame: .zero, configuration: config)
        wv.translatesAutoresizingMaskIntoConstraints = false
        wv.navigationDelegate = self
        view.addSubview(wv)
        NSLayoutConstraint.activate([
            wv.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor),
            wv.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            wv.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            wv.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
        self.webView = wv
        wv.load(URLRequest(url: startURL))
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        if isBeingDismissed || navigationController?.isBeingDismissed == true {
            complete(false, shouldDismiss: false)
        }
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url,
              let scheme = url.scheme?.lowercased(),
              scheme == "https"
                || (scheme == "http" && serverURL.isLocalNetworkHost && WebOrigin.from(url: url) == serverURL.origin) else {
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard let url = webView.url else { return }
        if !serverURL.contains(url) {
            visitedExternalIdP = true
            title = url.host ?? "Sign In"
        } else if visitedExternalIdP {
            complete(true, shouldDismiss: true)
        }
    }

    @objc private func didTapCancel() {
        complete(false, shouldDismiss: true)
    }

    @objc private func didTapDone() {
        complete(true, shouldDismiss: true)
    }

    private func complete(_ succeeded: Bool, shouldDismiss: Bool) {
        guard !finished else { return }
        finished = true
        webView?.stopLoading()
        webView?.navigationDelegate = nil
        webView?.removeFromSuperview()
        webView = nil
        let cb = completion
        completion = nil
        if shouldDismiss {
            dismiss(animated: true) { cb?(succeeded) }
        } else {
            cb?(succeeded)
        }
    }
}
