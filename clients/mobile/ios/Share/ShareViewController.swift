import Foundation
import ImpromptuIOSCore
import OSLog
import UIKit
import UniformTypeIdentifiers

/// Lightweight iOS Share Extension (links only `ImpromptuIOSCore`, never the embedded
/// Rust demo runtime). Streams shared URLs, text, images, audio, and PDFs/files into
/// the shared App Group `ShareInboxStore` in 64 KiB chunks to stay well inside the
/// 120 MiB Share Extension memory ceiling, then opens `impromptu://share?id=<uuid>`.
@MainActor
final class ShareViewController: UIViewController {
    private static let errorDomain = "is.suo.impromptu.share"

    private let logger = Logger(
        subsystem: Bundle.main.bundleIdentifier ?? "\(ImpromptuConstants.defaultBundleIdentifier)\(ImpromptuConstants.shareExtensionBundleSuffix)",
        category: "ShareExtension"
    )
    private let statusLabel = UILabel()
    private let spinner = UIActivityIndicatorView(style: .medium)
    private let cancelButton = UIButton(type: .system)

    private var hasStarted = false
    private var hasFinished = false
    private var activeTask: Task<Void, Never>?
    private var activeSession: ShareStagingSession?

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .clear
        setupStatusCard()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard !hasStarted else { return }
        hasStarted = true
        beginShareIntake()
    }

    private func setupStatusCard() {
        let card = UIVisualEffectView(effect: UIBlurEffect(style: .systemMaterial))
        card.translatesAutoresizingMaskIntoConstraints = false
        card.clipsToBounds = true
        card.layer.cornerRadius = 16
        card.layer.cornerCurve = .continuous

        spinner.translatesAutoresizingMaskIntoConstraints = false
        spinner.startAnimating()

        statusLabel.font = UIFont.preferredFont(forTextStyle: .subheadline)
        statusLabel.adjustsFontForContentSizeCategory = true
        statusLabel.textColor = .label
        statusLabel.textAlignment = .center
        statusLabel.numberOfLines = 2
        statusLabel.text = "Sharing to Impromptu…"

        cancelButton.setTitle("Cancel", for: .normal)
        cancelButton.titleLabel?.font = UIFont.preferredFont(forTextStyle: .body)
        cancelButton.titleLabel?.adjustsFontForContentSizeCategory = true
        cancelButton.addTarget(self, action: #selector(handleCancelTapped), for: .touchUpInside)

        let stack = UIStackView(arrangedSubviews: [spinner, statusLabel, cancelButton])
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.axis = .vertical
        stack.alignment = .center
        stack.spacing = 12
        stack.isLayoutMarginsRelativeArrangement = true
        stack.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 20, leading: 24, bottom: 16, trailing: 24)

        card.contentView.addSubview(stack)
        view.addSubview(card)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: card.contentView.topAnchor),
            stack.leadingAnchor.constraint(equalTo: card.contentView.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: card.contentView.trailingAnchor),
            stack.bottomAnchor.constraint(equalTo: card.contentView.bottomAnchor),
            card.centerXAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerXAnchor),
            card.centerYAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerYAnchor),
            card.widthAnchor.constraint(greaterThanOrEqualToConstant: 220),
            card.widthAnchor.constraint(lessThanOrEqualTo: view.safeAreaLayoutGuide.widthAnchor, constant: -48),
        ])
    }

    @objc private func handleCancelTapped() {
        guard !hasFinished else { return }
        hasFinished = true
        activeSession?.cancel()
        activeTask?.cancel()
        activeTask = nil
        activeSession = nil
        extensionContext?.cancelRequest(
            withError: NSError(domain: NSCocoaErrorDomain, code: NSUserCancelledError)
        )
    }

    private func beginShareIntake() {
        let appGroupId = Self.resolveAppGroupIdentifier()
        let store: ShareInboxStore
        switch ShareInboxStore.resolveAppGroupURL(appGroupIdentifier: appGroupId) {
        case let .success(inboxURL):
            store = ShareInboxStore(rootURL: inboxURL)
        case let .failure(error):
            logger.error("Share extension cannot open App Group: \(error.description, privacy: .public)")
            presentFailureAndCancel(error)
            return
        }
        let inputItems = (extensionContext?.inputItems as? [NSExtensionItem]) ?? []
        let captured = inputItems.map { item in
            CapturedExtensionItem(
                title: item.attributedTitle?.string,
                contentText: item.attributedContentText?.string,
                providers: (item.attachments ?? []).map(UncheckedProvider.init)
            )
        }

        activeTask = Task { @MainActor [weak self] in
            guard let self else { return }
            let sessionResult = await Task.detached(priority: .userInitiated) { () -> Result<ShareStagingSession, ShareIntakeError> in
                store.sweepExpired()
                do {
                    return .success(try store.beginStaging())
                } catch let err as ShareIntakeError {
                    return .failure(err)
                } catch {
                    return .failure(.ioFailure(error.localizedDescription))
                }
            }.value

            guard !Task.isCancelled, !self.hasFinished else {
                if case let .success(session) = sessionResult {
                    session.cancel()
                }
                return
            }

            let session: ShareStagingSession
            switch sessionResult {
            case let .success(created):
                session = created
                self.activeSession = created
            case let .failure(error):
                self.logger.error("Failed to start share staging: \(error.code, privacy: .public)")
                self.presentFailureAndCancel(error)
                return
            }

            let outcome = await Self.stageCapturedItems(captured, into: session)
            guard !Task.isCancelled, !self.hasFinished else {
                session.cancel()
                if case let .success(payload) = outcome.result {
                    _ = try? store.clearShare(id: payload.id)
                }
                return
            }
            self.activeSession = nil

            for skipped in outcome.skippedErrors {
                self.logger.warning("Skipped shared attachment: \(skipped.code, privacy: .public)")
            }

            switch outcome.result {
            case let .success(payload):
                guard let handoffURL = ShareIntakeURL.make(id: payload.id) else {
                    _ = try? store.clearShare(id: payload.id)
                    self.presentFailureAndCancel(.invalidShareId(payload.id))
                    return
                }
                if let firstSkipped = outcome.skippedErrors.first {
                    self.presentPartialWarningThenOpen(
                        skippedCount: outcome.skippedErrors.count,
                        firstError: firstSkipped,
                        handoffURL: handoffURL,
                        shareId: payload.id,
                        store: store
                    )
                } else {
                    self.openHostAppAndComplete(handoffURL)
                }
            case let .failure(error):
                let reported = (error == .emptyShare ? outcome.skippedErrors.first : nil) ?? error
                self.logger.error("Share staging failed: \(reported.code, privacy: .public)")
                self.presentFailureAndCancel(reported)
            }
        }
    }

    private func presentPartialWarningThenOpen(
        skippedCount: Int,
        firstError: ShareIntakeError,
        handoffURL: URL,
        shareId: String,
        store: ShareInboxStore
    ) {
        guard !hasFinished else { return }
        spinner.stopAnimating()
        let noun = skippedCount == 1 ? "1 item was" : "\(skippedCount) items were"
        let alert = UIAlertController(
            title: "Some Items Skipped",
            message: "\(noun) skipped. \(firstError.userFacingMessage)",
            preferredStyle: .alert
        )
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel) { [weak self] _ in
            guard let self, !self.hasFinished else { return }
            self.hasFinished = true
            _ = try? store.clearShare(id: shareId)
            self.extensionContext?.cancelRequest(
                withError: NSError(domain: NSCocoaErrorDomain, code: NSUserCancelledError)
            )
        })
        alert.addAction(UIAlertAction(title: "Continue", style: .default) { [weak self] _ in
            self?.openHostAppAndComplete(handoffURL)
        })
        present(alert, animated: true)
    }

    /// Opens `impromptu://share?id=<uuid>` via the public `UIResponder` chain
    /// `UIApplication.open(_:options:completionHandler:)` (iOS 17.5–18+, no private APIs).
    /// If iOS declines the handoff, the atomically staged payload remains in the App Group
    /// container and the host app ingests it on next foreground activation.
    private func openHostAppAndComplete(_ url: URL) {
        guard !hasFinished else { return }
        var responder: UIResponder? = self
        while let current = responder {
            if let application = current as? UIApplication {
                application.open(url, options: [:]) { [weak self] opened in
                    Task { @MainActor [weak self] in
                        self?.finishAfterOpenAttempt(opened: opened)
                    }
                }
                return
            }
            responder = current.next
        }
        finishAfterOpenAttempt(opened: false)
    }

    private func finishAfterOpenAttempt(opened: Bool) {
        guard !hasFinished else { return }
        if opened {
            hasFinished = true
            extensionContext?.completeRequest(returningItems: [], completionHandler: nil)
            return
        }
        spinner.stopAnimating()
        let alert = UIAlertController(
            title: "Saved to Impromptu",
            message: "Open Impromptu to finish importing your shared content.",
            preferredStyle: .alert
        )
        alert.addAction(UIAlertAction(title: "OK", style: .default) { [weak self] _ in
            guard let self, !self.hasFinished else { return }
            self.hasFinished = true
            self.extensionContext?.completeRequest(returningItems: [], completionHandler: nil)
        })
        present(alert, animated: true)
    }

    private func presentFailureAndCancel(_ error: ShareIntakeError) {
        guard !hasFinished else { return }
        spinner.stopAnimating()
        let nsError = NSError(
            domain: Self.errorDomain,
            code: 1,
            userInfo: [
                NSLocalizedDescriptionKey: error.description,
                "code": error.code,
            ]
        )
        let alert = UIAlertController(
            title: "Unable to Share",
            message: error.userFacingMessage,
            preferredStyle: .alert
        )
        alert.addAction(UIAlertAction(title: "OK", style: .default) { [weak self] _ in
            guard let self, !self.hasFinished else { return }
            self.hasFinished = true
            self.extensionContext?.cancelRequest(withError: nsError)
        })
        present(alert, animated: true)
    }

    private static func resolveAppGroupIdentifier(bundle: Bundle = .main) -> String {
        if let raw = bundle.object(forInfoDictionaryKey: ImpromptuConstants.appGroupInfoPlistKey) as? String {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty, !trimmed.hasPrefix("$(") {
                return trimmed
            }
        }
        return ImpromptuConstants.defaultAppGroupIdentifier
    }

    // MARK: - Attachment Staging (off main actor, streaming)

    private struct UncheckedProvider: @unchecked Sendable {
        let value: NSItemProvider
    }

    private struct CapturedExtensionItem: Sendable {
        let title: String?
        let contentText: String?
        let providers: [UncheckedProvider]
    }

    private struct StagingOutcome: Sendable {
        let result: Result<SharePayload, ShareIntakeError>
        let skippedErrors: [ShareIntakeError]
    }

    private enum LoadedScalar: Sendable {
        case url(URL)
        case text(String)
        case data(Data)
        case unsupported
    }

    private nonisolated static func stageCapturedItems(
        _ items: [CapturedExtensionItem],
        into session: ShareStagingSession
    ) async -> StagingOutcome {
        var skipped: [ShareIntakeError] = []
        var sawWebURL = false
        var sawExplicitText = false
        var fallbackContentTexts: [String] = []
        var processedAttachments = 0

        for item in items {
            if Task.isCancelled {
                session.cancel()
                return StagingOutcome(result: .failure(.cancelled), skippedErrors: skipped)
            }
            session.setTitleIfAbsent(item.title)
            if let content = item.contentText?.trimmingCharacters(in: .whitespacesAndNewlines),
               !content.isEmpty {
                fallbackContentTexts.append(content)
            }

            for wrapped in item.providers {
                if Task.isCancelled {
                    session.cancel()
                    return StagingOutcome(result: .failure(.cancelled), skippedErrors: skipped)
                }
                if processedAttachments >= NativeIntakeLimits.maxShareItems {
                    skipped.append(.tooManyItems(max: NativeIntakeLimits.maxShareItems))
                    continue
                }
                processedAttachments += 1
                do {
                    let flags = try await stageProvider(wrapped, into: session)
                    sawWebURL = sawWebURL || flags.sawWebURL
                    sawExplicitText = sawExplicitText || flags.sawText
                } catch ShareIntakeError.cancelled {
                    session.cancel()
                    return StagingOutcome(result: .failure(.cancelled), skippedErrors: skipped)
                } catch let err as ShareIntakeError {
                    skipped.append(err)
                } catch {
                    skipped.append(.ioFailure(error.localizedDescription))
                }
            }
        }

        // Safari often places the page title in `attributedContentText` when `attributedTitle` is nil.
        if let firstContent = fallbackContentTexts.first {
            if sawWebURL, firstContent.utf8.count <= NativeIntakeLimits.maxTitleBytes {
                session.setTitleIfAbsent(firstContent)
            } else if !sawExplicitText {
                for text in fallbackContentTexts {
                    do {
                        try session.appendText(text)
                    } catch let err as ShareIntakeError {
                        skipped.append(err)
                    } catch {
                        skipped.append(.ioFailure(error.localizedDescription))
                    }
                }
            }
        }

        if Task.isCancelled {
            session.cancel()
            return StagingOutcome(result: .failure(.cancelled), skippedErrors: skipped)
        }

        let commitResult = await Task.detached(priority: .userInitiated) { () -> Result<SharePayload, ShareIntakeError> in
            do {
                return .success(try session.commit())
            } catch let err as ShareIntakeError {
                return .failure(err)
            } catch {
                return .failure(.ioFailure(error.localizedDescription))
            }
        }.value
        return StagingOutcome(result: commitResult, skippedErrors: skipped)
    }

    private nonisolated static func stageProvider(
        _ wrapped: UncheckedProvider,
        into session: ShareStagingSession
    ) async throws -> (sawWebURL: Bool, sawText: Bool) {
        let provider = wrapped.value
        let suggestedName = provider.suggestedName

        if provider.hasItemConformingToTypeIdentifier(UTType.pdf.identifier) {
            try await stageFileRepresentation(
                wrapped,
                typeIdentifier: UTType.pdf.identifier,
                suggestedName: suggestedName,
                into: session
            )
            return (false, false)
        }

        if let audioType = preferredTypeIdentifier(in: provider, conformingTo: .audio) {
            try await stageFileRepresentation(
                wrapped,
                typeIdentifier: audioType,
                suggestedName: suggestedName,
                into: session
            )
            return (false, false)
        }

        if let imageType = preferredTypeIdentifier(in: provider, conformingTo: .image) {
            try await stageFileRepresentation(
                wrapped,
                typeIdentifier: imageType,
                suggestedName: suggestedName,
                into: session
            )
            return (false, false)
        }

        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            let loaded = try await loadScalarItem(wrapped, typeIdentifier: UTType.fileURL.identifier)
            if case let .url(fileURL) = loaded, fileURL.isFileURL {
                try await stageSecurityScopedFile(fileURL, suggestedName: suggestedName, into: session)
                return (false, false)
            }
            if case let .data(data) = loaded,
               let fileURL = URL(dataRepresentation: data, relativeTo: nil),
               fileURL.isFileURL {
                try await stageSecurityScopedFile(fileURL, suggestedName: suggestedName, into: session)
                return (false, false)
            }
            if let dataType = preferredTypeIdentifier(in: provider, conformingTo: .data) {
                try await stageFileRepresentation(
                    wrapped,
                    typeIdentifier: dataType,
                    suggestedName: suggestedName,
                    into: session
                )
                return (false, false)
            }
            throw ShareIntakeError.notRegularFile
        }

        if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
            let loaded = try await loadScalarItem(wrapped, typeIdentifier: UTType.url.identifier)
            var rawURLString: String?
            switch loaded {
            case let .url(url):
                if url.isFileURL {
                    try await stageSecurityScopedFile(url, suggestedName: suggestedName, into: session)
                    return (false, false)
                }
                rawURLString = url.absoluteString
            case let .text(text):
                rawURLString = text
            case let .data(data):
                rawURLString = String(data: data, encoding: .utf8)
            case .unsupported:
                break
            }
            var acceptedURL = false
            if let rawURLString, let valid = NormalizedServerURL.validateExternalURL(rawURLString) {
                if !session.setURLIfAbsent(valid.absoluteString) {
                    try session.appendText(valid.absoluteString)
                }
                acceptedURL = true
            }
            var acceptedText = false
            if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier),
               case let .text(companion)? = try? await loadScalarItem(wrapped, typeIdentifier: UTType.plainText.identifier) {
                let trimmed = companion.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty, trimmed != rawURLString?.trimmingCharacters(in: .whitespacesAndNewlines) {
                    try session.appendText(trimmed)
                    acceptedText = true
                }
            }
            if acceptedURL || acceptedText {
                return (acceptedURL, acceptedText)
            }
            throw ShareIntakeError.emptyShare
        }

        if let textType = provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier)
            ? UTType.plainText.identifier
            : (provider.hasItemConformingToTypeIdentifier(UTType.text.identifier) ? UTType.text.identifier : nil) {
            let loaded = try await loadScalarItem(wrapped, typeIdentifier: textType)
            switch loaded {
            case let .text(text):
                return (false, try session.appendText(text))
            case let .url(url) where url.isFileURL:
                try await stageSecurityScopedFile(url, suggestedName: suggestedName, into: session)
                return (false, false)
            case let .url(url):
                if session.setURLIfAbsent(url.absoluteString) {
                    return (true, false)
                }
                return (false, try session.appendText(url.absoluteString))
            case let .data(data):
                if let text = String(data: data, encoding: .utf8) {
                    return (false, try session.appendText(text))
                }
                let ut = UTType(textType)
                try session.stageData(
                    data,
                    suggestedName: suggestedName,
                    mimeType: ut?.preferredMIMEType ?? "text/plain",
                    fallbackExtension: ut?.preferredFilenameExtension ?? "txt"
                )
                return (false, false)
            case .unsupported:
                throw ShareIntakeError.emptyShare
            }
        }

        if let dataType = preferredTypeIdentifier(
            in: provider,
            conformingTo: .data,
            excluding: [UTType.propertyList.identifier]
        ) {
            try await stageFileRepresentation(
                wrapped,
                typeIdentifier: dataType,
                suggestedName: suggestedName,
                into: session
            )
            return (false, false)
        }

        throw ShareIntakeError.emptyShare
    }

    private nonisolated static func preferredTypeIdentifier(
        in provider: NSItemProvider,
        conformingTo target: UTType,
        excluding: Set<String> = []
    ) -> String? {
        var skippedExcluded = false
        for identifier in provider.registeredTypeIdentifiers {
            if excluding.contains(identifier) {
                skippedExcluded = true
                continue
            }
            if let type = UTType(identifier), type.conforms(to: target) {
                return identifier
            }
        }
        if skippedExcluded {
            return nil
        }
        return provider.hasItemConformingToTypeIdentifier(target.identifier) ? target.identifier : nil
    }

    private nonisolated static func stageFileRepresentation(
        _ wrapped: UncheckedProvider,
        typeIdentifier: String,
        suggestedName: String?,
        into session: ShareStagingSession
    ) async throws {
        let utType = UTType(typeIdentifier)
        let preferredMIME = utType?.preferredMIMEType
        let preferredExt = utType?.preferredFilenameExtension
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            // Copy synchronously inside the callback: iOS deletes the temporary file on return.
            _ = wrapped.value.loadFileRepresentation(forTypeIdentifier: typeIdentifier) { tempURL, error in
                if let error {
                    continuation.resume(throwing: ShareIntakeError.ioFailure(error.localizedDescription))
                    return
                }
                guard let tempURL else {
                    continuation.resume(throwing: ShareIntakeError.notRegularFile)
                    return
                }
                let extType = tempURL.pathExtension.isEmpty ? nil : UTType(filenameExtension: tempURL.pathExtension)
                let mime = preferredMIME ?? extType?.preferredMIMEType
                let fallbackExt = preferredExt ?? (tempURL.pathExtension.isEmpty ? nil : tempURL.pathExtension)
                do {
                    _ = try session.stageFile(
                        from: tempURL,
                        suggestedName: suggestedName ?? tempURL.lastPathComponent,
                        mimeType: mime,
                        fallbackExtension: fallbackExt
                    )
                    continuation.resume()
                } catch {
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    private nonisolated static func stageSecurityScopedFile(
        _ fileURL: URL,
        suggestedName: String?,
        into session: ShareStagingSession
    ) async throws {
        try await Task.detached(priority: .userInitiated) {
            let accessed = fileURL.startAccessingSecurityScopedResource()
            defer {
                if accessed { fileURL.stopAccessingSecurityScopedResource() }
            }
            let ext = fileURL.pathExtension
            let utType = ext.isEmpty ? nil : UTType(filenameExtension: ext)
            _ = try session.stageFile(
                from: fileURL,
                suggestedName: suggestedName ?? fileURL.lastPathComponent,
                mimeType: utType?.preferredMIMEType,
                fallbackExtension: ext.isEmpty ? nil : ext
            )
        }.value
    }

    private nonisolated static func loadScalarItem(
        _ wrapped: UncheckedProvider,
        typeIdentifier: String
    ) async throws -> LoadedScalar {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<LoadedScalar, Error>) in
            wrapped.value.loadItem(forTypeIdentifier: typeIdentifier, options: nil) { item, error in
                if let error {
                    continuation.resume(throwing: ShareIntakeError.ioFailure(error.localizedDescription))
                    return
                }
                if let url = item as? URL {
                    continuation.resume(returning: .url(url))
                } else if let nsURL = item as? NSURL {
                    continuation.resume(returning: .url(nsURL as URL))
                } else if let str = item as? String {
                    continuation.resume(returning: .text(str))
                } else if let nsStr = item as? NSString {
                    continuation.resume(returning: .text(nsStr as String))
                } else if let data = item as? Data {
                    continuation.resume(returning: .data(data))
                } else if let nsData = item as? NSData {
                    continuation.resume(returning: .data(nsData as Data))
                } else {
                    continuation.resume(returning: .unsupported)
                }
            }
        }
    }
}
