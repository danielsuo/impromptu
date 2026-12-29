import Foundation
import ImpromptuIOSCore
import Network
import UIKit
import WebKit

/// Breaks the strong retain cycle between `WKUserContentController` and its message handler
/// so Zone B `WKWebView` instances deallocate immediately before `WKWebsiteDataStore.remove`.
final class WeakScriptMessageHandlerWithReply: NSObject, WKScriptMessageHandlerWithReply {
    private weak var delegate: WKScriptMessageHandlerWithReply?

    init(delegate: WKScriptMessageHandlerWithReply) {
        self.delegate = delegate
        super.init()
    }

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        guard let delegate else {
            replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: "Bridge is closed."))
            return
        }
        delegate.userContentController(userContentController, didReceive: message, replyHandler: replyHandler)
    }
}

extension WKFrameInfo {
    func makeFrameContext(webViewURL: URL?) -> FrameContext {
        let origin = WebOrigin(
            scheme: securityOrigin.`protocol`,
            host: securityOrigin.host,
            port: securityOrigin.port > 0 ? securityOrigin.port : nil
        )
        return FrameContext(
            isMainFrame: isMainFrame,
            securityOrigin: origin,
            frameURL: request.url,
            webViewURL: webViewURL
        )
    }
}

/// Serves Zone A static assets (either a verified, opted-in OTA release's `www/` directory
/// or the bundled `<App>.app/www/` fallback) on `capacitor://localhost` via
/// `WKURLSchemeHandler` with strict path confinement inside the active `www/` root.
final class ZoneASchemeHandler: NSObject, WKURLSchemeHandler {
    private let rootLock = NSLock()
    private var wwwRoot: URL?
    private var activeTasks = Set<ObjectIdentifier>()

    init(wwwRoot: URL?) {
        self.wwwRoot = wwwRoot?.standardizedFileURL
        super.init()
    }

    var currentWWWRoot: URL? {
        rootLock.lock()
        defer { rootLock.unlock() }
        return wwwRoot
    }

    /// Atomically swaps the confined `www/` root served on `capacitor://localhost`.
    /// Callers must pass only the active `www/` directory itself (never a parent directory).
    func updateWWWRoot(_ newRoot: URL?) {
        rootLock.lock()
        wwwRoot = newRoot?.standardizedFileURL
        rootLock.unlock()
    }

    func webView(_ webView: WKWebView, start urlSchemeTask: WKURLSchemeTask) {
        let taskId = ObjectIdentifier(urlSchemeTask)
        activeTasks.insert(taskId)

        guard let requestURL = urlSchemeTask.request.url else {
            finishError(task: urlSchemeTask, id: taskId, code: NSURLErrorBadURL)
            return
        }
        let method = (urlSchemeTask.request.httpMethod ?? "GET").uppercased()
        guard method == "GET" || method == "HEAD" else {
            sendResponse(
                task: urlSchemeTask,
                id: taskId,
                url: requestURL,
                statusCode: 405,
                mimeType: "text/plain; charset=utf-8",
                body: Data("Method Not Allowed".utf8),
                includeBody: true
            )
            return
        }
        guard let wwwRoot = currentWWWRoot else {
            sendResponse(
                task: urlSchemeTask,
                id: taskId,
                url: requestURL,
                statusCode: 500,
                mimeType: "text/plain; charset=utf-8",
                body: Data("Bundled Zone A assets (www/index.html) are missing.".utf8),
                includeBody: method == "GET"
            )
            return
        }

        switch ZoneAAssetResolver.resolve(requestURL: requestURL, wwwRoot: wwwRoot) {
        case let .success(asset):
            do {
                let data = try Data(contentsOf: asset.fileURL, options: [.mappedIfSafe])
                sendResponse(
                    task: urlSchemeTask,
                    id: taskId,
                    url: requestURL,
                    statusCode: 200,
                    mimeType: asset.mimeType,
                    body: data,
                    includeBody: method == "GET"
                )
            } catch {
                sendResponse(
                    task: urlSchemeTask,
                    id: taskId,
                    url: requestURL,
                    statusCode: 500,
                    mimeType: "text/plain; charset=utf-8",
                    body: Data("Failed to read bundled asset.".utf8),
                    includeBody: method == "GET"
                )
            }
        case .failure(.invalidOrigin), .failure(.forbiddenPath):
            sendResponse(
                task: urlSchemeTask,
                id: taskId,
                url: requestURL,
                statusCode: 403,
                mimeType: "text/plain; charset=utf-8",
                body: Data("Forbidden".utf8),
                includeBody: method == "GET"
            )
        case .failure(.notFound):
            sendResponse(
                task: urlSchemeTask,
                id: taskId,
                url: requestURL,
                statusCode: 404,
                mimeType: "text/plain; charset=utf-8",
                body: Data("Not Found".utf8),
                includeBody: method == "GET"
            )
        }
    }

    func webView(_ webView: WKWebView, stop urlSchemeTask: WKURLSchemeTask) {
        activeTasks.remove(ObjectIdentifier(urlSchemeTask))
    }

    private func sendResponse(
        task: WKURLSchemeTask,
        id: ObjectIdentifier,
        url: URL,
        statusCode: Int,
        mimeType: String,
        body: Data,
        includeBody: Bool
    ) {
        guard activeTasks.contains(id) else { return }
        let headers: [String: String] = [
            "Content-Type": mimeType,
            "Content-Length": String(body.count),
            "Cache-Control": "no-store",
            "X-Content-Type-Options": "nosniff",
            "Referrer-Policy": "no-referrer",
            "Cross-Origin-Resource-Policy": "same-origin",
        ]
        guard let response = HTTPURLResponse(
            url: url,
            statusCode: statusCode,
            httpVersion: "HTTP/1.1",
            headerFields: headers
        ) else {
            finishError(task: task, id: id, code: NSURLErrorUnknown)
            return
        }
        task.didReceive(response)
        if includeBody, !body.isEmpty, activeTasks.contains(id) {
            task.didReceive(body)
        }
        if activeTasks.remove(id) != nil {
            task.didFinish()
        }
    }

    private func finishError(task: WKURLSchemeTask, id: ObjectIdentifier, code: Int) {
        guard activeTasks.remove(id) != nil else { return }
        task.didFailWithError(NSError(domain: NSURLErrorDomain, code: code))
    }
}

/// Observes `NWPathMonitor` connectivity/cost/Low Data Mode, `ProcessInfo` Low Power Mode
/// (`.NSProcessInfoPowerStateDidChange`), and available disk space
/// (`volumeAvailableCapacityForImportantUsage`) for `WarmPolicy`, `HostConstraints`, and 0-RTT offline boot.
@MainActor
final class NetworkEnvironmentMonitor: NSObject {
    private let monitor = NWPathMonitor()
    private let queue = DispatchQueue(label: "is.suo.impromptu.network-monitor")
    private var isSatisfied = true
    private var isExpensive = false
    private var isConstrained = false
    private var isLowPowerMode = ProcessInfo.processInfo.isLowPowerModeEnabled
    private(set) var hasReceivedInitialPath = false
    private var observingPowerState = false
    var onConnectivityChanged: ((Bool) -> Void)?
    var onConstraintsChanged: ((HostConstraints) -> Void)?

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    func start() {
        isLowPowerMode = ProcessInfo.processInfo.isLowPowerModeEnabled
        if !observingPowerState {
            observingPowerState = true
            NotificationCenter.default.addObserver(
                self,
                selector: #selector(handlePowerStateDidChange(_:)),
                name: .NSProcessInfoPowerStateDidChange,
                object: nil
            )
        }
        monitor.pathUpdateHandler = { [weak self] path in
            let satisfied = path.status == .satisfied
            let expensive = path.isExpensive
            let constrained = path.isConstrained
            Task { @MainActor [weak self] in
                guard let self else { return }
                let previous = self.isSatisfied
                let hadInitial = self.hasReceivedInitialPath
                let previousConstraints = HostConstraints(
                    lowData: self.isConstrained,
                    lowPower: self.isLowPowerMode
                )
                self.isSatisfied = satisfied
                self.isExpensive = expensive
                self.isConstrained = constrained
                self.isLowPowerMode = ProcessInfo.processInfo.isLowPowerModeEnabled
                self.hasReceivedInitialPath = true
                let nextConstraints = HostConstraints(
                    lowData: constrained,
                    lowPower: self.isLowPowerMode
                )
                if !hadInitial || previousConstraints != nextConstraints {
                    self.onConstraintsChanged?(nextConstraints)
                }
                if hadInitial && previous != satisfied {
                    self.onConnectivityChanged?(satisfied)
                }
            }
        }
        monitor.start(queue: queue)
    }

    func stop() {
        if observingPowerState {
            observingPowerState = false
            NotificationCenter.default.removeObserver(
                self,
                name: .NSProcessInfoPowerStateDidChange,
                object: nil
            )
        }
        monitor.cancel()
    }

    /// `.NSProcessInfoPowerStateDidChange` is delivered on an arbitrary queue; hop to `@MainActor`
    /// and read the latest `isLowPowerModeEnabled` so rapid toggles cannot apply out of order.
    @objc nonisolated private func handlePowerStateDidChange(_ notification: Notification) {
        Task { @MainActor [weak self] in
            guard let self, self.observingPowerState else { return }
            let next = self.currentConstraints()
            self.isLowPowerMode = next.lowPower
            self.onConstraintsChanged?(next)
        }
    }

    func currentConstraints() -> HostConstraints {
        let constrained = hasReceivedInitialPath ? isConstrained : monitor.currentPath.isConstrained
        return HostConstraints(
            lowData: constrained,
            lowPower: ProcessInfo.processInfo.isLowPowerModeEnabled
        )
    }

    func snapshot() -> NetworkEnvironment {
        let path = monitor.currentPath
        let satisfied = hasReceivedInitialPath ? isSatisfied : (path.status == .satisfied)
        let expensive = hasReceivedInitialPath ? isExpensive : path.isExpensive
        let constraints = currentConstraints()
        return NetworkEnvironment(
            isSatisfied: satisfied,
            isExpensive: expensive,
            isConstrained: constraints.lowData,
            availableStorageBytes: Self.queryAvailableStorageBytes(),
            isLowPowerMode: constraints.lowPower
        )
    }

    private static func queryAvailableStorageBytes() -> Int64? {
        let homeURL = URL(fileURLWithPath: NSHomeDirectory())
        guard let values = try? homeURL.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]) else {
            return nil
        }
        return values.volumeAvailableCapacityForImportantUsage
    }
}
