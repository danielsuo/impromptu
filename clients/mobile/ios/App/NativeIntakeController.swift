import AVFAudio
import Foundation
import ImpromptuIOSCore
import OSLog
import WebKit

/// Ready, visible, trusted-origin `WKWebView` eligible to receive buffered native actions.
@MainActor
struct NativeIntakeTarget {
    let token: NativeIntakeSurfaceToken
    weak var webView: WKWebView?
    let isURLAllowed: (URL?) -> Bool
}

@MainActor
protocol NativeIntakeHost: AnyObject {
    func nativeIntakeActiveTarget() -> NativeIntakeTarget?
    func nativeIntakeZoneAWebView(forGeneration generation: UInt64) -> WKWebView?
}

/// Host-app coordinator bridging Home Screen Quick Actions, `impromptu://action/*`,
/// `impromptu://share?id=<uuid>`, and the App Group `ShareInboxStore` into the active
/// Zone A, Zone B, or Demo `WKWebView` via `ImpNativeIntake`.
@MainActor
final class NativeIntakeController {
    weak var host: NativeIntakeHost?

    private let bundleIdentifier: String
    private let logger: Logger
    private let store: ShareInboxStore?
    private let storeUnavailableError: ShareIntakeError?
    private let zoneATrackKey = "imp.native-intake.\(UUID().uuidString.lowercased())"

    private var queue = NativeActionQueue()
    private var gates: [NativeIntakeSurface: NativeIntakeGate] = [:]
    private var activeFlushTask: Task<Void, Never>?
    private var activeReclaimTask: Task<Void, Never>?
    private var needsReflush = false
    private var isSweeping = false

    init(bundleIdentifier: String, appGroupIdentifier: String) {
        self.bundleIdentifier = bundleIdentifier
        self.logger = Logger(subsystem: bundleIdentifier, category: "NativeIntake")
        switch ShareInboxStore.resolveAppGroupURL(appGroupIdentifier: appGroupIdentifier) {
        case let .success(inboxURL):
            self.store = ShareInboxStore(rootURL: inboxURL)
            self.storeUnavailableError = nil
        case let .failure(error):
            self.store = nil
            self.storeUnavailableError = error
            logger.error("Share intake disabled: \(error.description, privacy: .public)")
        }
    }

    @discardableResult
    func handleShortcutItemType(_ type: String) -> Bool {
        guard let action = NativeShortcutAction.fromShortcutItemType(
            type,
            bundleIdentifier: bundleIdentifier
        ) else {
            return false
        }
        enqueueShortcut(action)
        return true
    }

    func enqueueShortcut(_ action: NativeShortcutAction) {
        queue.enqueue(.shortcut(action))
        scheduleFlush()
    }

    func handleShareURL(id: String) {
        guard let canonical = try? ShareInboxStore.validateShareId(id) else {
            logger.warning("Ignoring malformed share URL identifier.")
            return
        }
        guard !queue.hasSeenShare(id: canonical) else {
            scheduleFlush()
            return
        }
        guard let store else {
            let reason = storeUnavailableError?.description ?? "App Group container unavailable."
            logger.error("Cannot ingest share \(canonical, privacy: .public): \(reason, privacy: .public)")
            return
        }
        Task { @MainActor [weak self] in
            let result = await Task.detached(priority: .userInitiated) { () -> Result<SharePayload, ShareIntakeError> in
                do {
                    return .success(try store.loadShare(id: canonical))
                } catch let err as ShareIntakeError {
                    return .failure(err)
                } catch {
                    return .failure(.ioFailure(error.localizedDescription))
                }
            }.value
            guard let self else { return }
            switch result {
            case let .success(payload):
                if self.queue.enqueue(.share(payload)) != nil {
                    self.scheduleFlush()
                }
            case let .failure(error):
                self.logger.error(
                    "Failed to load staged share \(canonical, privacy: .public): \(error.code, privacy: .public)"
                )
            }
        }
    }

    /// Sweeps expired/orphaned files (> 24h) and ingests any staged shares whose
    /// `impromptu://share?id=<uuid>` open request could not launch the host app directly.
    func sweepAndIngestPendingShares() {
        guard let store, !isSweeping else { return }
        isSweeping = true
        Task { @MainActor [weak self] in
            let outcome = await Task.detached(priority: .utility) { () -> (removed: Int, payloads: [SharePayload]) in
                let removed = store.sweepExpired()
                let ids = store.listPendingShareIds()
                var payloads: [SharePayload] = []
                for id in ids {
                    if let payload = try? store.loadShare(id: id) {
                        payloads.append(payload)
                    }
                }
                return (removed, payloads)
            }.value
            guard let self else { return }
            self.isSweeping = false
            if outcome.removed > 0 {
                self.logger.info("Swept \(outcome.removed) expired share inbox entries.")
            }
            var enqueuedAny = false
            for payload in outcome.payloads {
                if self.queue.enqueue(.share(payload)) != nil {
                    enqueuedAny = true
                }
            }
            if enqueuedAny {
                self.scheduleFlush()
            }
        }
    }

    func markZoneAReset() {
        queue.markZoneAReset()
    }

    func revokeSurface(_ surface: NativeIntakeSurface) {
        queue.revokeSurface(surface)
        gates.removeValue(forKey: surface)
    }

    func scheduleFlush() {
        if activeFlushTask != nil {
            needsReflush = true
            return
        }
        guard queue.count > 0 else { return }
        activeFlushTask = Task { @MainActor [weak self] in
            guard let self else { return }
            await self.runFlushLoop()
            self.activeFlushTask = nil
            if self.needsReflush {
                self.needsReflush = false
                self.scheduleFlush()
            }
        }
    }

    func flush() async {
        scheduleFlush()
        while let task = activeFlushTask {
            await task.value
        }
    }

    func handleMessage(
        body: Any,
        frame: FrameContext,
        token: NativeIntakeSurfaceToken,
        pairedServer: NormalizedServerURL?,
        onReady: (() -> Void)? = nil,
        replyHandler: @escaping (Any?, String?) -> Void
    ) {
        var gate = gates[token.surface] ?? NativeIntakeGate()
        let now = ProcessInfo.processInfo.systemUptime
        let request: NativeIntakeRequest
        do {
            switch token.surface {
            case .zoneA:
                request = try gate.authorizeZoneA(frame: frame, body: body, now: now)
            case .zoneB, .demo:
                guard let pairedServer else {
                    throw BridgeError.unauthorizedFrame("Missing paired server origin.")
                }
                request = try gate.authorizeZoneB(
                    frame: frame,
                    pairedServer: pairedServer,
                    body: body,
                    now: now
                )
            }
            gates[token.surface] = gate
        } catch let err as BridgeError {
            gates[token.surface] = gate
            replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            return
        } catch {
            gates[token.surface] = gate
            replyHandler(nil, BridgeError.encodeReplyError(code: "invalid_envelope", message: "Invalid request."))
            return
        }

        if request == .ready || request == .drainPending {
            onReady?()
        }

        Task { @MainActor [weak self] in
            guard let self else {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: "Host unavailable."))
                return
            }
            do {
                let (reply, prevalidated) = try await self.dispatch(request, from: token)
                if !prevalidated {
                    try reply.validate(maxBytes: request.maxReplyBytes, rejectTier1Keys: true)
                }
                replyHandler(reply.toFoundation(), nil)
            } catch let err as ShareIntakeError {
                replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            } catch let err as BridgeError {
                replyHandler(nil, BridgeError.encodeReplyError(code: err.code, message: err.description))
            } catch {
                replyHandler(nil, BridgeError.encodeReplyError(code: "bridge_error", message: error.localizedDescription))
            }
        }
    }

    private func isActiveReadyTarget(_ token: NativeIntakeSurfaceToken) -> Bool {
        guard let target = host?.nativeIntakeActiveTarget(),
              target.token == token,
              let webView = target.webView else {
            return false
        }
        return target.isURLAllowed(webView.url)
    }

    private func dispatch(
        _ request: NativeIntakeRequest,
        from token: NativeIntakeSurfaceToken
    ) async throws -> (reply: JSONValue, prevalidated: Bool) {
        switch request {
        case .ready:
            if isActiveReadyTarget(token) {
                await flush()
            }
            return (.object(["ok": .bool(true)]), false)

        case .drainPending:
            while let task = activeFlushTask {
                await task.value
            }
            guard isActiveReadyTarget(token) else {
                return (.object(["actions": .array([])]), false)
            }
            if token.surface != .zoneA {
                await reclaimUnconsumedFromZoneA()
                while let task = activeFlushTask {
                    await task.value
                }
                guard isActiveReadyTarget(token) else {
                    return (.object(["actions": .array([])]), false)
                }
            }
            let drained = queue.drainPending(for: token)
            return (.object(["actions": .array(drained.map { $0.action.toJSONValue() })]), false)

        case let .readShareItem(id, path, offset, length):
            guard queue.isShareAuthorized(id: id, for: token.surface) else {
                throw ShareIntakeError.shareUnauthorized
            }
            let store = try requireStore()
            let maxReplyBytes = request.maxReplyBytes
            let reply = try await Task.detached(priority: .userInitiated) {
                let chunk = try store.readShareItem(id: id, path: path, offset: offset, length: length)
                let json = chunk.toJSONValue()
                try json.validate(maxBytes: maxReplyBytes, rejectTier1Keys: true)
                return json
            }.value
            guard queue.isShareAuthorized(id: id, for: token.surface) else {
                throw ShareIntakeError.shareUnauthorized
            }
            return (reply, true)

        case let .clearShare(id):
            if !queue.isShareAuthorized(id: id, for: token.surface) {
                if queue.wasShareCleared(id: id, for: token.surface) {
                    return (.object(["ok": .bool(true), "deleted": .bool(false)]), false)
                }
                throw ShareIntakeError.shareUnauthorized
            }
            let store = try requireStore()
            let deleted = try await Task.detached(priority: .userInitiated) {
                try store.clearShare(id: id)
            }.value
            queue.markShareCleared(id: id)
            return (.object([
                "ok": .bool(true),
                "deleted": .bool(deleted),
            ]), false)

        case .checkMicrophonePermission:
            let status: String
            switch AVAudioApplication.shared.recordPermission {
            case .granted:
                status = "granted"
            case .denied:
                status = "denied"
            case .undetermined:
                status = "prompt"
            @unknown default:
                status = "prompt"
            }
            return (.object(["status": .string(status)]), false)
        }
    }

    private func requireStore() throws -> ShareInboxStore {
        if let store { return store }
        throw storeUnavailableError ?? ShareIntakeError.appGroupUnavailable(ImpromptuConstants.defaultAppGroupIdentifier)
    }

    private func runFlushLoop() async {
        repeat {
            needsReflush = false
            guard let target = host?.nativeIntakeActiveTarget(),
                  let webView = target.webView,
                  target.isURLAllowed(webView.url) else {
                return
            }
            if target.token.surface != .zoneA {
                await reclaimUnconsumedFromZoneA()
                guard let refreshed = host?.nativeIntakeActiveTarget(),
                      refreshed.token == target.token,
                      let refreshedWV = refreshed.webView,
                      refreshedWV === webView,
                      refreshed.isURLAllowed(refreshedWV.url) else {
                    needsReflush = true
                    continue
                }
            }
            let batch = queue.beginDispatch(to: target.token)
            guard !batch.isEmpty else { continue }
            let trackKey = target.token.surface == .zoneA ? zoneATrackKey : ""
            for item in batch {
                guard let current = host?.nativeIntakeActiveTarget(),
                      current.token == target.token,
                      let currentWV = current.webView,
                      currentWV === webView,
                      current.isURLAllowed(currentWV.url) else {
                    queue.completeDispatch(seq: item.seq, to: target.token, outcome: .failed)
                    needsReflush = true
                    continue
                }
                let payload = item.action.toJSONValue()
                guard (try? payload.validate(
                    maxBytes: NativeIntakeLimits.maxActionPayloadBytes,
                    rejectTier1Keys: true
                )) != nil else {
                    logger.error("Dropping native action exceeding envelope bounds.")
                    queue.completeDispatch(seq: item.seq, to: target.token, outcome: .delivered(consumed: true))
                    continue
                }
                let outcome = await Self.evaluateDispatch(
                    on: currentWV,
                    payload: payload.toFoundation(),
                    seq: String(item.seq),
                    trackKey: trackKey
                )
                queue.completeDispatch(seq: item.seq, to: target.token, outcome: outcome)
            }
        } while needsReflush
    }

    private func reclaimUnconsumedFromZoneA() async {
        if let existing = activeReclaimTask {
            await existing.value
            return
        }
        guard !queue.zoneAHandoffCandidates().isEmpty else { return }
        let task = Task { @MainActor [weak self] in
            guard let self else { return }
            await self.performZoneAReclaim()
        }
        activeReclaimTask = task
        await task.value
        if activeReclaimTask == task {
            activeReclaimTask = nil
        }
    }

    private func performZoneAReclaim() async {
        let candidates = queue.zoneAHandoffCandidates()
        guard !candidates.isEmpty else { return }
        var byGen: [UInt64: [UInt64]] = [:]
        for candidate in candidates {
            byGen[candidate.generation, default: []].append(candidate.seq)
        }
        var reclaimed = Set<UInt64>()
        var consumed = Set<UInt64>()
        for (gen, seqs) in byGen {
            guard let zoneAWV = host?.nativeIntakeZoneAWebView(forGeneration: gen) else {
                // Zone A reloaded or terminated before consuming these items.
                reclaimed.formUnion(seqs)
                continue
            }
            let returned = await Self.evaluateReclaim(
                on: zoneAWV,
                seqs: seqs.map(String.init),
                trackKey: zoneATrackKey
            )
            if let returned {
                for seq in seqs {
                    if returned.contains(seq) {
                        reclaimed.insert(seq)
                    } else {
                        consumed.insert(seq)
                    }
                }
            } else {
                reclaimed.formUnion(seqs)
            }
        }
        queue.resolveZoneAHandoff(reclaimedSeqs: reclaimed, consumedSeqs: consumed)
    }

    private static func evaluateDispatch(
        on webView: WKWebView,
        payload: Any,
        seq: String,
        trackKey: String
    ) async -> NativeActionQueue.DispatchOutcome {
        await withCheckedContinuation { continuation in
            webView.callAsyncJavaScript(
                NativeIntakeScripts.dispatchActionScript,
                arguments: [
                    "payload": payload,
                    "seq": seq,
                    "trackKey": trackKey,
                ],
                in: nil,
                in: .page
            ) { result in
                switch result {
                case let .success(value):
                    let consumed = (value as? Bool) ?? false
                    continuation.resume(returning: .delivered(consumed: consumed))
                case .failure:
                    continuation.resume(returning: .failed)
                }
            }
        }
    }

    private static func evaluateReclaim(
        on webView: WKWebView,
        seqs: [String],
        trackKey: String
    ) async -> Set<UInt64>? {
        await withCheckedContinuation { continuation in
            webView.callAsyncJavaScript(
                NativeIntakeScripts.reclaimZoneAActionsScript,
                arguments: [
                    "seqs": seqs,
                    "trackKey": trackKey,
                ],
                in: nil,
                in: .page
            ) { result in
                switch result {
                case let .success(value):
                    guard let strings = value as? [String] else {
                        continuation.resume(returning: [])
                        return
                    }
                    continuation.resume(returning: Set(strings.compactMap(UInt64.init)))
                case .failure:
                    continuation.resume(returning: nil)
                }
            }
        }
    }
}
