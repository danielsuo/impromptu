import Foundation
import ImpromptuIOSCore
import UIKit
import WebKit

/// Shared `WKWebView` construction, outer-scroll pinning, download response policy, and
/// teardown plumbing used by both Zone A (`RootViewController`) and Zone B (`InstanceViewManager`)
/// so the two surfaces cannot diverge.
@MainActor
enum WebViewShell {
    static var launchSurfaceColor: UIColor {
        UIColor(named: "LaunchBackground") ?? .systemBackground
    }

    static func makeConfiguration(
        dataStore: WKWebsiteDataStore,
        userContentController: WKUserContentController
    ) -> WKWebViewConfiguration {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = dataStore
        config.allowsInlineMediaPlayback = true
        config.mediaTypesRequiringUserActionForPlayback = [.audio, .video]
        // Match iOS Safari: keep user pinch-zoom enabled (up to 5x) while <imp-shell>
        // appends `maximum-scale=1` to suppress WebKit's <16px input-focus auto-zoom.
        config.ignoresViewportScaleLimits = true
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        let pagePrefs = WKWebpagePreferences()
        pagePrefs.allowsContentJavaScript = true
        config.defaultWebpagePreferences = pagePrefs
        config.userContentController = userContentController
        return config
    }

    static func makeWebView(
        configuration: WKWebViewConfiguration,
        surfaceColor: UIColor,
        navigationDelegate: WKNavigationDelegate,
        uiDelegate: WKUIDelegate,
        scrollPinner: PinnedWebViewScrollDelegate,
        allowsBackForwardNavigationGestures: Bool = false
    ) -> WKWebView {
        let wv = WKWebView(frame: .zero, configuration: configuration)
        wv.translatesAutoresizingMaskIntoConstraints = false
        wv.navigationDelegate = navigationDelegate
        wv.uiDelegate = uiDelegate
        scrollPinner.attach(to: wv)
        wv.scrollView.delegate = scrollPinner
        wv.allowsBackForwardNavigationGestures = allowsBackForwardNavigationGestures
        wv.scrollView.contentInsetAdjustmentBehavior = .never
        wv.scrollView.keyboardDismissMode = .interactive
        wv.scrollView.bounces = false
        wv.scrollView.alwaysBounceVertical = false
        wv.scrollView.alwaysBounceHorizontal = false
        wv.isOpaque = false
        applySurfaceColor(surfaceColor, to: wv)
        #if DEBUG
        wv.isInspectable = true
        #endif
        return wv
    }

    static func applySurfaceColor(_ color: UIColor, to webView: WKWebView) {
        webView.backgroundColor = color
        webView.scrollView.backgroundColor = color
        webView.underPageBackgroundColor = color
    }

    static func teardown(
        _ webView: WKWebView,
        handlerNames: [String],
        scrollPinner: PinnedWebViewScrollDelegate? = nil,
        downloadCoordinator: WebViewDownloadCoordinator? = nil
    ) {
        downloadCoordinator?.cancelDownloads(for: webView)
        webView.endEditing(true)
        webView.stopLoading()
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        webView.scrollView.delegate = nil
        scrollPinner?.detach(from: webView)
        let ucc = webView.configuration.userContentController
        for name in handlerNames {
            ucc.removeScriptMessageHandler(forName: name, contentWorld: .page)
        }
        ucc.removeAllUserScripts()
        webView.removeFromSuperview()
    }

    /// Converts unrenderable main-frame responses (e.g. `application/octet-stream`) into
    /// `WKDownload` only when the response URL passes the surface's same-origin download policy.
    static func responsePolicy(
        for navigationResponse: WKNavigationResponse,
        isURLAllowed: (URL) -> Bool
    ) -> WKNavigationResponsePolicy {
        guard navigationResponse.isForMainFrame, !navigationResponse.canShowMIMEType else {
            return .allow
        }
        guard let url = navigationResponse.response.url, isURLAllowed(url) else {
            return .cancel
        }
        return .download
    }

    static func configurePopover(_ controller: UIViewController, sourceView: UIView) {
        if let popover = controller.popoverPresentationController {
            popover.sourceView = sourceView
            popover.sourceRect = CGRect(
                x: sourceView.bounds.midX,
                y: sourceView.bounds.midY,
                width: 1,
                height: 1
            )
            popover.permittedArrowDirections = []
        }
    }
}

/// Pins unzoomed outer `WKScrollView` offsets to `(0, 0)` on `100dvh` shells that scroll inside
/// inner containers, preventing WebKit's input-focus pan from pushing the header off-screen while
/// preserving inner scrolling, interactive keyboard dismiss, and pinch-zoom.
///
/// Also flushes `WKWebView` layout (without resizing frames or mutating insets/DOM) when
/// `adjustedContentInset` changes or an outer pan gesture finishes. On iOS 26/27, WebKit delays
/// `visualViewport.resize` after `adjustedContentInset` changes on keyboard open and drops it
/// permanently when a drag-dismiss clears the inset while the outer scroll view is still
/// tracking/dragging.
@MainActor
final class PinnedWebViewScrollDelegate: NSObject, UIScrollViewDelegate {
    weak var webView: WKWebView?
    private var isResettingScrollOffset = false
    private var isFlushingLayout = false
    private var isLayoutFlushScheduled = false

    func attach(to webView: WKWebView) {
        if self.webView !== webView {
            if let previous = self.webView {
                detach(from: previous)
            }
            isLayoutFlushScheduled = false
        }
        self.webView = webView
        webView.scrollView.panGestureRecognizer.removeTarget(self, action: #selector(handlePanGesture(_:)))
        webView.scrollView.panGestureRecognizer.addTarget(self, action: #selector(handlePanGesture(_:)))
    }

    func detach(from webView: WKWebView) {
        webView.scrollView.panGestureRecognizer.removeTarget(self, action: #selector(handlePanGesture(_:)))
        if self.webView === webView {
            self.webView = nil
            isLayoutFlushScheduled = false
        }
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard let wv = webView, scrollView === wv.scrollView, !isResettingScrollOffset else {
            return
        }
        isResettingScrollOffset = true
        defer { isResettingScrollOffset = false }
        wv.resetKeyboardScrollOffsetIfUnzoomed()
    }

    func scrollViewDidChangeAdjustedContentInset(_ scrollView: UIScrollView) {
        guard let wv = webView, scrollView === wv.scrollView else { return }
        flushVisibleViewportLayout(wv)
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
        guard let wv = webView, scrollView === wv.scrollView else { return }
        flushVisibleViewportLayout(wv)
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) {
        guard let wv = webView, scrollView === wv.scrollView else { return }
        flushVisibleViewportLayout(wv)
    }

    @objc func handlePanGesture(_ gesture: UIPanGestureRecognizer) {
        guard let wv = webView else { return }
        switch gesture.state {
        case .ended, .cancelled, .failed:
            flushVisibleViewportLayout(wv)
        default:
            break
        }
    }

    private func flushVisibleViewportLayout(_ wv: WKWebView) {
        performLayoutFlush(wv)
        guard !isLayoutFlushScheduled else { return }
        isLayoutFlushScheduled = true
        // Re-flush on the next main-queue turn after UIScrollView clears isTracking/isDragging.
        DispatchQueue.main.async { [weak self, weak wv] in
            guard let self else { return }
            guard let wv, self.webView === wv else {
                if self.webView == nil { self.isLayoutFlushScheduled = false }
                return
            }
            self.isLayoutFlushScheduled = false
            self.performLayoutFlush(wv)
        }
    }

    private func performLayoutFlush(_ wv: WKWebView) {
        guard !isFlushingLayout else { return }
        isFlushingLayout = true
        defer { isFlushingLayout = false }
        wv.setNeedsLayout()
        wv.layoutIfNeeded()
    }
}

/// Shared `WKDownloadDelegate` for Zone A and Zone B `<a download>` and same-origin `blob:`
/// downloads. Writes each file into an isolated UUID subdirectory under `temporaryDirectory`,
/// presents the iOS Share Sheet (`UIActivityViewController`), and removes the temp directory on
/// completion, failure, cancellation, or `WKWebView` teardown.
@MainActor
final class WebViewDownloadCoordinator: NSObject, WKDownloadDelegate {
    enum Scope {
        case zoneA
        case zoneB(NormalizedServerURL)

        func allowsDownloadURL(_ url: URL) -> Bool {
            switch self {
            case .zoneA:
                return WebDownloadPolicy.allowsZoneADownloadURL(url)
            case let .zoneB(server):
                return WebDownloadPolicy.allowsZoneBDownloadURL(url, pairedServer: server)
            }
        }

        func allowsRedirect(to url: URL) -> Bool {
            switch self {
            case .zoneA:
                return WebDownloadPolicy.allowsZoneARedirect(to: url)
            case let .zoneB(server):
                return WebDownloadPolicy.allowsZoneBRedirect(to: url, pairedServer: server)
            }
        }
    }

    private struct ActiveDownload {
        // `WKDownload.delegate` is weak, so retaining the in-flight download avoids a cycle
        // while keeping it alive until finish, failure, rejection, or cancellation.
        let download: WKDownload
        weak var webView: WKWebView?
        let scope: Scope
        var directoryURL: URL?
        var fileURL: URL?
    }

    private let rootDirectory: URL
    private let presentFile: @MainActor (URL) async -> Void
    private var active: [ObjectIdentifier: ActiveDownload] = [:]
    private var presentationTask: Task<Void, Never>?

    init(
        rootDirectory: URL = FileManager.default.temporaryDirectory
            .appendingPathComponent("imp-downloads", isDirectory: true),
        presentFile: @escaping @MainActor (URL) async -> Void
    ) {
        self.rootDirectory = rootDirectory
        self.presentFile = presentFile
        super.init()
        try? FileManager.default.removeItem(at: rootDirectory)
    }

    func attach(_ download: WKDownload, from webView: WKWebView, scope: Scope) {
        let id = ObjectIdentifier(download)
        active[id] = ActiveDownload(
            download: download,
            webView: webView,
            scope: scope,
            directoryURL: nil,
            fileURL: nil
        )
        download.delegate = self
    }

    func cancelDownloads(for webView: WKWebView) {
        let matching = active.filter { $0.value.webView === webView || $0.value.webView == nil }
        for (id, entry) in matching {
            active.removeValue(forKey: id)
            entry.download.cancel(nil)
            Self.removeDirectory(entry.directoryURL)
        }
    }

    func cancelAll() {
        let snapshot = active
        active.removeAll()
        for entry in snapshot.values {
            entry.download.cancel(nil)
            Self.removeDirectory(entry.directoryURL)
        }
    }

    func download(
        _ download: WKDownload,
        decideDestinationUsing response: URLResponse,
        suggestedFilename: String,
        completionHandler: @escaping (URL?) -> Void
    ) {
        let id = ObjectIdentifier(download)
        guard var entry = active[id],
              Self.isVisibleInWindow(entry.webView),
              let checkedURL = response.url ?? download.originalRequest?.url,
              entry.scope.allowsDownloadURL(checkedURL),
              WebDownloadPolicy.allowsExpectedContentLength(response.expectedContentLength) else {
            if let removed = active.removeValue(forKey: id) {
                Self.removeDirectory(removed.directoryURL)
            }
            completionHandler(nil)
            return
        }
        let dirURL = rootDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        do {
            try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)
        } catch {
            active.removeValue(forKey: id)
            completionHandler(nil)
            return
        }
        let safeName = WebDownloadPolicy.sanitizeFilename(suggestedFilename)
        let fileURL = dirURL.appendingPathComponent(safeName, isDirectory: false)
        entry.directoryURL = dirURL
        entry.fileURL = fileURL
        active[id] = entry
        completionHandler(fileURL)
    }

    func download(
        _ download: WKDownload,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        decisionHandler: @escaping (WKDownload.RedirectPolicy) -> Void
    ) {
        let id = ObjectIdentifier(download)
        guard let entry = active[id],
              entry.webView != nil,
              let targetURL = request.url,
              entry.scope.allowsRedirect(to: targetURL) else {
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }

    func downloadDidFinish(_ download: WKDownload) {
        let id = ObjectIdentifier(download)
        guard let entry = active.removeValue(forKey: id),
              let dirURL = entry.directoryURL,
              let fileURL = entry.fileURL else {
            return
        }
        guard let sourceWebView = entry.webView,
              Self.isVisibleInWindow(sourceWebView),
              let attrs = try? FileManager.default.attributesOfItem(atPath: fileURL.path),
              let size = (attrs[.size] as? NSNumber)?.int64Value,
              size >= 0,
              size <= WebDownloadPolicy.maxExpectedBytes else {
            Self.removeDirectory(dirURL)
            return
        }
        // Serialize Share Sheet presentations so UIKit never drops a second concurrent
        // `present(_:animated:)` mid-transition (which would skip `completionWithItemsHandler`).
        let previous = presentationTask
        let presenter = presentFile
        presentationTask = Task { @MainActor [weak sourceWebView] in
            defer { Self.removeDirectory(dirURL) }
            await previous?.value
            guard Self.isVisibleInWindow(sourceWebView) else { return }
            await presenter(fileURL)
        }
    }

    func download(
        _ download: WKDownload,
        didFailWithError error: Error,
        resumeData: Data?
    ) {
        let id = ObjectIdentifier(download)
        if let entry = active.removeValue(forKey: id) {
            Self.removeDirectory(entry.directoryURL)
        }
    }

    private static func isVisibleInWindow(_ view: UIView?) -> Bool {
        guard let view, view.window != nil else { return false }
        var current: UIView? = view
        while let node = current {
            if node.isHidden || node.alpha <= 0 {
                return false
            }
            current = node.superview
        }
        return true
    }

    private static func removeDirectory(_ url: URL?) {
        guard let url else { return }
        try? FileManager.default.removeItem(at: url)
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
        guard SafeInsets.isOuterScrollUnzoomed(
            isZooming: isZooming,
            isZoomBouncing: isZoomBouncing,
            zoomScale: zoomScale
        ) else {
            return
        }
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
        if scrollView.layer.animation(forKey: "bounds.origin") != nil {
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

extension ThemePreference {
    var uiUserInterfaceStyle: UIUserInterfaceStyle {
        switch self {
        case .system: return .unspecified
        case .light: return .light
        case .dark: return .dark
        }
    }
}
