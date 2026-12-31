import Foundation

/// Dismissal strategy passed from `LiveActivityCoordinator` to `LiveActivityDriving.end(...)`.
public enum LiveActivityDismissal: Equatable, Sendable {
    case immediate
    case systemDefault
    case afterSeconds(TimeInterval)
}

/// Structured end reason accepted by `liveActivity.end`.
public enum LiveActivityEndReason: String, Equatable, Sendable, CaseIterable {
    case completed
    case idle
    case disconnect
    case user

    public func defaultDismissal(explicitImmediate: Bool?) -> LiveActivityDismissal {
        if explicitImmediate == true {
            return .immediate
        }
        switch self {
        case .disconnect, .idle, .user:
            return .immediate
        case .completed:
            return .afterSeconds(ImpromptuLiveActivityLimits.completedDismissAfterSeconds)
        }
    }
}

/// Validated route override carried on `liveActivity.sync` (`{ view, channel?, thread? }`).
public struct LiveActivityRouteInput: Equatable, Sendable {
    public let view: LiveActivityView
    public let channel: String?
    public let thread: String?

    public init(view: LiveActivityView, channel: String? = nil, thread: String? = nil) throws {
        // Validate against `LiveActivityDeepLink`'s exact allowlist & secret-token checks.
        let probe = try LiveActivityDeepLink(
            target: .demo,
            view: view,
            channel: channel,
            thread: thread
        )
        self.view = probe.view
        self.channel = probe.channel
        self.thread = probe.thread
    }
}

/// Validated payload for `liveActivity.sync` (accepts either a raw `chromeSummary` snapshot or
/// explicit structured counts/phase, plus optional redacted headline, `activeForm`, and progress).
public struct LiveActivitySyncRequest: Equatable, Sendable {
    public let snapshot: ChromeSummarySnapshot
    public let workspaceLabel: String?
    public let endWhenIdle: Bool

    public init(
        snapshot: ChromeSummarySnapshot,
        workspaceLabel: String? = nil,
        endWhenIdle: Bool = false
    ) {
        self.snapshot = snapshot
        self.workspaceLabel = workspaceLabel
        self.endWhenIdle = endWhenIdle
    }
}

/// Canonical operation identifiers exposed by the `live_activity.v1` `ImpHost` contract.
public enum LiveActivityBridgeOp: String, Equatable, Sendable, CaseIterable {
    case getStatus = "liveActivity.getStatus"
    case sync = "liveActivity.sync"
    case end = "liveActivity.end"
    case startDemo = "liveActivity.startDemo"
    case stepDemo = "liveActivity.stepDemo"
    case stopDemo = "liveActivity.stopDemo"

    /// Whether executing this operation should cancel any host-side Demo Mode auto-cycle timer.
    public var cancelsDemoAutoCycle: Bool {
        switch self {
        case .getStatus, .stepDemo:
            return false
        case .sync, .end, .startDemo, .stopDemo:
            return true
        }
    }
}

/// Typed, capability-gated `imp-host-v1` (`live_activity.v1`) operations.
public enum LiveActivityBridgeRequest: Equatable, Sendable {
    case getStatus
    case sync(LiveActivitySyncRequest)
    case end(reason: LiveActivityEndReason, immediate: Bool?)
    case startDemo(workspaceLabel: String?)
    case stepDemo
    case stopDemo

    /// Operations namespace prefix owned by `live_activity.v1`.
    public static let operationPrefix = "liveActivity."

    private static let forbiddenCrossInstanceKeys: Set<String> = [
        "pairing_id",
        "pairingId",
        "instance_id",
        "instanceId",
    ]

    private static let allowedSyncKeys: Set<String> = [
        "chromeSummary",
        "workspaceLabel",
        "runningAgents",
        "needsYouCount",
        "activeTasks",
        "phase",
        "headline",
        "activeForm",
        "progress",
        "progressPermille",
        "route",
        "offline",
        "completed",
        "endWhenIdle",
    ]

    private static let allowedEndKeys: Set<String> = ["reason", "immediate"]
    private static let allowedStartDemoKeys: Set<String> = ["workspaceLabel"]
    private static let allowedRouteKeys: Set<String> = ["view", "channel", "thread"]

    /// Returns `true` when `envelope.op` belongs to the `live_activity.v1` namespace.
    public static func handles(_ envelope: BridgeEnvelope) -> Bool {
        envelope.op.hasPrefix(operationPrefix)
    }

    /// Canonical operation identifier for this decoded request.
    public var op: LiveActivityBridgeOp {
        switch self {
        case .getStatus:
            return .getStatus
        case .sync:
            return .sync
        case .end:
            return .end
        case .startDemo:
            return .startDemo
        case .stepDemo:
            return .stepDemo
        case .stopDemo:
            return .stopDemo
        }
    }

    /// Demo simulation controls are restricted strictly to Demo Mode (or native Zone A controls).
    public var requiresDemoContext: Bool {
        switch self {
        case .startDemo, .stepDemo, .stopDemo:
            return true
        case .getStatus, .sync, .end:
            return false
        }
    }

    /// Decodes and validates a `live_activity.v1` request, failing closed when the capability is
    /// disabled, cross-instance handles are supplied, unknown fields appear, or Demo ops are invoked
    /// from a non-Demo Zone B origin.
    public static func decode(
        _ envelope: BridgeEnvelope,
        capabilityEnabled: Bool,
        isDemoContext: Bool
    ) throws -> LiveActivityBridgeRequest {
        guard capabilityEnabled else {
            throw BridgeError.unknownOp(envelope.op)
        }
        let args = envelope.args
        for key in args.keys where forbiddenCrossInstanceKeys.contains(key) {
            throw BridgeError.crossInstanceHandleForbidden(key)
        }

        guard let op = LiveActivityBridgeOp(rawValue: envelope.op) else {
            throw BridgeError.unknownOp(envelope.op)
        }

        let request: LiveActivityBridgeRequest
        switch op {
        case .getStatus:
            try rejectUnknownKeys(args, allowed: [], op: envelope.op)
            request = .getStatus

        case .sync:
            try rejectUnknownKeys(args, allowed: allowedSyncKeys, op: envelope.op)
            request = .sync(try decodeSync(args))

        case .end:
            try rejectUnknownKeys(args, allowed: allowedEndKeys, op: envelope.op)
            let reason: LiveActivityEndReason
            if let raw = try optionalString(args, keys: ["reason"], maxChars: 32) {
                guard let parsed = LiveActivityEndReason(rawValue: raw) else {
                    throw BridgeError.invalidArguments("liveActivity.end reason is invalid")
                }
                reason = parsed
            } else {
                reason = .user
            }
            let immediate = try optionalBool(args, key: "immediate")
            request = .end(reason: reason, immediate: immediate)

        case .startDemo:
            try rejectUnknownKeys(args, allowed: allowedStartDemoKeys, op: envelope.op)
            let label = try optionalString(
                args,
                keys: ["workspaceLabel"],
                maxChars: ImpromptuLiveActivityLimits.maxRawInputLength
            )
            request = .startDemo(workspaceLabel: label)

        case .stepDemo:
            try rejectUnknownKeys(args, allowed: [], op: envelope.op)
            request = .stepDemo

        case .stopDemo:
            try rejectUnknownKeys(args, allowed: [], op: envelope.op)
            request = .stopDemo
        }

        if request.requiresDemoContext && !isDemoContext {
            throw BridgeError.unknownOp(envelope.op)
        }
        return request
    }

    private static func decodeSync(_ args: [String: JSONValue]) throws -> LiveActivitySyncRequest {
        let workspaceLabel = try optionalString(
            args,
            keys: ["workspaceLabel"],
            maxChars: ImpromptuLiveActivityLimits.maxRawInputLength
        )
        let headline = try optionalString(
            args,
            keys: ["headline"],
            maxChars: ImpromptuLiveActivityLimits.maxRawInputLength
        )
        let activeForm = try optionalString(
            args,
            keys: ["activeForm"],
            maxChars: ImpromptuLiveActivityLimits.maxRawInputLength
        )
        let progressPermille = try decodeProgress(args)
        let route = try decodeOptionalRoute(args["route"])
        let explicitOffline = try optionalBool(args, key: "offline")
        let explicitCompleted = try optionalBool(args, key: "completed")
        let endWhenIdle = try optionalBool(args, key: "endWhenIdle") ?? false

        var explicitPhase: LiveActivityPhase?
        if let rawPhase = try optionalString(args, keys: ["phase"], maxChars: 32) {
            guard let parsed = LiveActivityPhase(rawValue: rawPhase) else {
                throw BridgeError.invalidArguments("liveActivity.sync phase is invalid")
            }
            explicitPhase = parsed
        }

        let isOffline = explicitOffline ?? (explicitPhase == .offline)
        let isCompleted = explicitCompleted ?? (explicitPhase == .completed)

        if let summaryValue = nonNullValue(args, keys: ["chromeSummary"]) {
            let routeTuple = route.map { (view: $0.view, channel: $0.channel, thread: $0.thread) }
            let snapshot = try ChromeSummarySnapshot.fromChromeSummaryJSON(
                summaryValue,
                headline: headline,
                activeForm: activeForm,
                progressPermille: progressPermille,
                isOffline: isOffline,
                isCompleted: isCompleted,
                route: routeTuple
            )
            return LiveActivitySyncRequest(
                snapshot: snapshot,
                workspaceLabel: workspaceLabel,
                endWhenIdle: endWhenIdle
            )
        }

        let running = try optionalCount(args, keys: ["runningAgents"])
        let needsYou = try optionalCount(args, keys: ["needsYouCount"])
        let tasks = try optionalCount(args, keys: ["activeTasks"])
        guard running != nil || needsYou != nil || tasks != nil || explicitPhase != nil else {
            throw BridgeError.invalidArguments(
                "liveActivity.sync requires chromeSummary or structured counts/phase"
            )
        }

        let effectiveNeedsYou: Int
        if let needsYou {
            effectiveNeedsYou = needsYou
        } else if explicitPhase == .needsYou {
            effectiveNeedsYou = 1
        } else {
            effectiveNeedsYou = 0
        }

        let effectiveRunning: Int
        if let running {
            effectiveRunning = running
        } else if explicitPhase == .running && (tasks ?? 0) == 0 {
            effectiveRunning = 1
        } else {
            effectiveRunning = 0
        }

        let snapshot = ChromeSummarySnapshot(
            runningAgents: effectiveRunning,
            needsYouCount: effectiveNeedsYou,
            activeTasks: tasks ?? 0,
            isOffline: isOffline,
            isCompleted: isCompleted,
            headline: headline,
            activeForm: activeForm,
            progressPermille: progressPermille,
            viewOverride: route?.view,
            channel: route?.channel,
            thread: route?.thread
        )
        return LiveActivitySyncRequest(
            snapshot: snapshot,
            workspaceLabel: workspaceLabel,
            endWhenIdle: endWhenIdle
        )
    }

    private static func decodeProgress(_ args: [String: JSONValue]) throws -> Int? {
        if let rawPermille = args["progressPermille"], !rawPermille.isNull {
            guard let value = rawPermille.safeInt64Value,
                  (0...Int64(ImpromptuLiveActivityLimits.progressScale)).contains(value) else {
                throw BridgeError.invalidArguments("progressPermille must be an integer in 0...1000")
            }
            return Int(value)
        }
        if let rawProgress = args["progress"], !rawProgress.isNull {
            guard let value = rawProgress.finiteDoubleValue, value >= 0.0, value <= 1.0 else {
                throw BridgeError.invalidArguments("progress must be a finite number in 0.0...1.0")
            }
            return ImpromptuActivityAttributes.ContentState.permille(fromFraction: value)
        }
        return nil
    }

    private static func decodeOptionalRoute(_ value: JSONValue?) throws -> LiveActivityRouteInput? {
        guard let value, !value.isNull else { return nil }
        guard let obj = value.objectValue else {
            throw BridgeError.invalidArguments("route must be a JSON object")
        }
        try rejectUnknownKeys(obj, allowed: allowedRouteKeys, op: "liveActivity.sync.route")
        guard let rawView = obj["view"]?.stringValue,
              let view = LiveActivityView(rawValue: rawView.trimmingCharacters(in: .whitespacesAndNewlines)) else {
            throw BridgeError.invalidArguments(
                "route.view must be one of needs_you, chat, tasks, flywheel, diff"
            )
        }
        let channel = try optionalString(obj, keys: ["channel"], maxChars: ImpromptuLiveActivityLimits.maxDeepLinkTokenLength)
        let thread = try optionalString(obj, keys: ["thread"], maxChars: ImpromptuLiveActivityLimits.maxDeepLinkTokenLength)
        do {
            return try LiveActivityRouteInput(view: view, channel: channel, thread: thread)
        } catch let err as LiveActivityDeepLinkError {
            throw BridgeError.invalidArguments(err.description)
        }
    }

    private static func rejectUnknownKeys(
        _ dict: [String: JSONValue],
        allowed: Set<String>,
        op: String
    ) throws {
        for key in dict.keys where !allowed.contains(key) {
            throw BridgeError.invalidArguments("\(op) does not accept argument '\(key)'")
        }
    }

    private static func nonNullValue(_ dict: [String: JSONValue], keys: [String]) -> JSONValue? {
        for key in keys {
            if let val = dict[key], !val.isNull { return val }
        }
        return nil
    }

    private static func optionalString(
        _ dict: [String: JSONValue],
        keys: [String],
        maxChars: Int
    ) throws -> String? {
        for key in keys {
            guard let raw = dict[key], !raw.isNull else { continue }
            guard let str = raw.stringValue else {
                throw BridgeError.invalidArguments("\(key) must be a string")
            }
            let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { return nil }
            return trimmed.count > maxChars ? String(trimmed.prefix(maxChars)) : trimmed
        }
        return nil
    }

    private static func optionalBool(_ dict: [String: JSONValue], key: String) throws -> Bool? {
        guard let raw = dict[key], !raw.isNull else { return nil }
        guard let val = raw.boolValue else {
            throw BridgeError.invalidArguments("\(key) must be a boolean")
        }
        return val
    }

    private static func optionalCount(_ dict: [String: JSONValue], keys: [String]) throws -> Int? {
        for key in keys {
            guard let raw = dict[key], !raw.isNull else { continue }
            guard let val = raw.safeInt64Value, val >= 0 else {
                throw BridgeError.invalidArguments("\(key) must be a non-negative integer")
            }
            return Int(min(Int64(ImpromptuLiveActivityLimits.maxBadgeCount), val))
        }
        return nil
    }
}

/// Public, Tier-1-free status snapshot returned by `liveActivity.getStatus` and mutation ops.
/// APNs push tokens are intentionally omitted so device tokens never cross into WebView JS.
public struct LiveActivityStatus: Equatable, Sendable {
    public let supported: Bool
    public let enabled: Bool
    public let active: Bool
    public let isDemo: Bool
    public let demoStepIndex: Int?
    public let phase: LiveActivityPhase?
    public let runningAgents: Int
    public let needsYouCount: Int
    public let activeTasks: Int
    public let throttled: Bool
    public let deduplicated: Bool

    public init(
        supported: Bool,
        enabled: Bool,
        active: Bool,
        isDemo: Bool = false,
        demoStepIndex: Int? = nil,
        phase: LiveActivityPhase? = nil,
        runningAgents: Int = 0,
        needsYouCount: Int = 0,
        activeTasks: Int = 0,
        throttled: Bool = false,
        deduplicated: Bool = false
    ) {
        self.supported = supported
        self.enabled = enabled
        self.active = active
        self.isDemo = isDemo
        self.demoStepIndex = demoStepIndex
        self.phase = phase
        self.runningAgents = max(0, runningAgents)
        self.needsYouCount = max(0, needsYouCount)
        self.activeTasks = max(0, activeTasks)
        self.throttled = throttled
        self.deduplicated = deduplicated
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "capability": .string(ImpromptuLiveActivityLimits.capability),
            "supported": .bool(supported),
            "enabled": .bool(enabled),
            "active": .bool(active),
            "isDemo": .bool(isDemo),
            "demoStep": demoStepIndex.map { .int(Int64($0)) } ?? .null,
            "phase": phase.map { .string($0.rawValue) } ?? .null,
            "runningAgents": .int(Int64(runningAgents)),
            "needsYouCount": .int(Int64(needsYouCount)),
            "activeTasks": .int(Int64(activeTasks)),
            "throttled": .bool(throttled),
            "deduplicated": .bool(deduplicated),
        ])
    }
}

/// Deterministic, local-only Demo Mode Live Activity sequence allowing immediate Dynamic Island
/// and Lock Screen testing in TestFlight without a paired server or remote APNs.
public enum DemoLiveActivityScenario {
    public struct Step: Equatable, Sendable {
        public let index: Int
        public let snapshot: ChromeSummarySnapshot
    }

    public static let steps: [Step] = [
        Step(
            index: 0,
            snapshot: ChromeSummarySnapshot(
                runningAgents: 3,
                needsYouCount: 0,
                activeTasks: 2,
                headline: "Constraint propagation & naked-pair pruning",
                activeForm: "Running 17-clue uniqueness suite (18/48 grids)",
                progressPermille: 375,
                viewOverride: .tasks
            )
        ),
        Step(
            index: 1,
            snapshot: ChromeSummarySnapshot(
                runningAgents: 2,
                needsYouCount: 1,
                activeTasks: 2,
                headline: "Decision needed: enable X-Wing heuristic on hard tier",
                activeForm: "Awaiting sign-off while benchmark shard finishes",
                progressPermille: 625,
                viewOverride: .needsYou,
                channel: "sudoku"
            )
        ),
        Step(
            index: 2,
            snapshot: ChromeSummarySnapshot(
                runningAgents: 1,
                needsYouCount: 0,
                activeTasks: 1,
                headline: "Verifying final bitmask diff & zero-alloc solver",
                activeForm: "Checking deterministic replay across 48/48 puzzles",
                progressPermille: 875,
                viewOverride: .diff
            )
        ),
        Step(
            index: 3,
            snapshot: ChromeSummarySnapshot(
                runningAgents: 0,
                needsYouCount: 0,
                activeTasks: 0,
                isCompleted: true,
                headline: "All 48 Sudoku fixtures solved & verified",
                activeForm: "Median solve latency 0.42 ms · 0 regressions",
                progressPermille: 1_000,
                viewOverride: .tasks
            )
        ),
    ]

    public static func step(at index: Int) -> Step {
        let count = steps.count
        let normalized = ((index % count) + count) % count
        return steps[normalized]
    }
}

/// Platform-agnostic seam over iOS `ActivityKit` (backed by `ActivityKitLiveActivityDriver` in
/// `App/LiveActivityManager.swift` and a deterministic fake in `ImpromptuIOSCoreTests`).
public protocol LiveActivityDriving: Sendable {
    /// True when the OS and device support `ActivityKit` Live Activities (iOS 16.1+; target 17.5+).
    func isSupported() -> Bool
    /// Mirrors `ActivityAuthorizationInfo().areActivitiesEnabled`.
    func areActivitiesEnabled() -> Bool
    /// Requests a new local Live Activity and returns its opaque `Activity.id`.
    func start(
        attributes: ImpromptuActivityAttributes,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async throws -> String
    /// Pushes a dynamic `ContentState` update to an existing Live Activity.
    /// Returns `true` when the activity is still live, or `false` if the user dismissed it or iOS expired it.
    @discardableResult
    func update(
        activityId: String,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async -> Bool
    /// Ends an active Live Activity with the requested dismissal policy.
    func end(
        activityId: String,
        finalState: ImpromptuActivityAttributes.ContentState?,
        dismissal: LiveActivityDismissal
    ) async
    /// Ends any orphaned Live Activities left over from a previous process launch.
    func endAllStale(excludingActivityId: String?) async
}

/// Native-only lifecycle event for per-pairing ActivityKit APNs push-to-update tokens.
public enum LiveActivityPushTokenEvent: Equatable, Sendable {
    case updated(pairingId: String?, instanceId: String, tokenHex: String)
    case cleared(pairingId: String?, instanceId: String)
}

/// Errors raised exclusively by local payload/driver checks inside `LiveActivityCoordinator`.
public enum LiveActivityError: Error, Equatable, Sendable, CustomStringConvertible {
    case payloadTooLarge(bytes: Int, limit: Int)
    case startFailed(String)

    public var description: String {
        switch self {
        case let .payloadTooLarge(bytes, limit):
            return "Live Activity payload (\(bytes) B) exceeds \(limit) B limit."
        case let .startFailed(reason):
            return "Live Activity could not start: \(reason)"
        }
    }
}

/// Concurrency-safe lifecycle state machine managing throttling, semantic deduplication,
/// single-activity ownership, Demo simulation, APNs push-token forwarding, and graceful no-op
/// when Live Activities are unsupported or disabled in iOS Settings.
public actor LiveActivityCoordinator {
    public struct Configuration: Equatable, Sendable {
        public let minUpdateIntervalSeconds: TimeInterval
        public let urgentMinUpdateIntervalSeconds: TimeInterval
        public let staleAfterSeconds: TimeInterval
        public let maxPayloadBytes: Int

        public init(
            minUpdateIntervalSeconds: TimeInterval = ImpromptuLiveActivityLimits.defaultMinUpdateIntervalSeconds,
            urgentMinUpdateIntervalSeconds: TimeInterval = ImpromptuLiveActivityLimits.urgentMinUpdateIntervalSeconds,
            staleAfterSeconds: TimeInterval = ImpromptuLiveActivityLimits.defaultStaleAfterSeconds,
            maxPayloadBytes: Int = ImpromptuLiveActivityLimits.maxActivityPayloadBytes
        ) {
            self.minUpdateIntervalSeconds = max(0, minUpdateIntervalSeconds)
            self.urgentMinUpdateIntervalSeconds = max(0, min(minUpdateIntervalSeconds, urgentMinUpdateIntervalSeconds))
            self.staleAfterSeconds = max(30, staleAfterSeconds)
            self.maxPayloadBytes = min(4_096, max(512, maxPayloadBytes))
        }
    }

    private struct ActiveSession: Sendable {
        let activityId: String
        /// Trimmed raw caller instance ID (or `"demo"` for Demo Mode) so disconnect/end and bridge status
        /// scoping remain exact even when `attributes.instanceId` was redacted to `"workspace"`.
        let ownerInstanceId: String
        /// Optional canonical lowercase `pairing_id` isolating push tokens when two pairings share an `instance_id`.
        let ownerPairingId: String?
        let generation: UInt64
        let attributes: ImpromptuActivityAttributes
        var lastDeliveredState: ImpromptuActivityAttributes.ContentState
        var lastDeliveredAt: TimeInterval
        var pendingState: ImpromptuActivityAttributes.ContentState?
        var demoStepIndex: Int?
    }

    private struct InFlightStart: Sendable {
        let ownerInstanceId: String
        let isDemo: Bool
        let generation: UInt64
    }

    private let driver: LiveActivityDriving
    private let configuration: Configuration
    private let nowDate: @Sendable () -> Date
    private let nowMonotonic: @Sendable () -> TimeInterval
    private var activeSession: ActiveSession?
    private var inFlightStart: InFlightStart?
    /// Monotonic token bumped on every session start, replacement, dismissal, or authorization drop
    /// so suspended `driver.start`/`driver.update` calls never resurrect ended sessions or orphan activities.
    private var sessionGeneration: UInt64 = 0
    private var pushTokenObserver: (@Sendable (String, String) -> Void)?
    private var pushTokenEventObserver: (@Sendable (LiveActivityPushTokenEvent) -> Void)?
    private var pushToStartTokenObserver: (@Sendable (String) -> Void)?
    private var latestPushTokensByInstance: [String: String] = [:]
    private var latestPushTokensByPairing: [String: (instanceId: String, tokenHex: String)] = [:]
    private var pendingStartPushTokens: [String: Data] = [:]
    private var latestPushToStartTokenHex: String?

    public init(
        driver: LiveActivityDriving,
        configuration: Configuration = Configuration(),
        nowDate: @escaping @Sendable () -> Date = { Date() },
        nowMonotonic: @escaping @Sendable () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    ) {
        self.driver = driver
        self.configuration = configuration
        self.nowDate = nowDate
        self.nowMonotonic = nowMonotonic
    }

    /// Registers a native-only observer for hex-encoded ActivityKit APNs push tokens (for future
    /// server push-to-update integration). Never forwarded to WebView JavaScript.
    public func setPushTokenObserver(_ observer: (@Sendable (String, String) -> Void)?) {
        self.pushTokenObserver = observer
    }

    /// Registers a native-only observer for per-pairing ActivityKit push-token updates and clears.
    public func setPushTokenEventObserver(_ observer: (@Sendable (LiveActivityPushTokenEvent) -> Void)?) {
        self.pushTokenEventObserver = observer
    }

    /// Registers a native-only observer for hex-encoded ActivityKit `pushToStartTokenUpdates` (iOS 17.2+).
    public func setPushToStartTokenObserver(_ observer: (@Sendable (String) -> Void)?) {
        self.pushToStartTokenObserver = observer
    }

    /// Records a raw ActivityKit `pushToStartToken` (deduplicated, never exposed to WebView JS).
    public func recordPushToStartToken(_ tokenData: Data) {
        guard !tokenData.isEmpty, tokenData.count <= 256 else { return }
        let hex = Self.hexEncode(tokenData)
        guard latestPushToStartTokenHex != hex else { return }
        latestPushToStartTokenHex = hex
        pushToStartTokenObserver?(hex)
    }

    public func latestPushToStartToken() -> String? {
        latestPushToStartTokenHex
    }

    /// Applies a sanitized remote APNs `content-state` update observed via `activity.contentUpdates`.
    @discardableResult
    public func handleRemoteContentUpdate(
        activityId: String,
        state: ImpromptuActivityAttributes.ContentState
    ) -> LiveActivityStatus? {
        guard var session = activeSession,
              session.activityId == activityId,
              !session.attributes.isDemo else {
            return nil
        }
        guard state != session.lastDeliveredState,
              state.updatedAtEpochSeconds >= session.lastDeliveredState.updatedAtEpochSeconds else {
            return Self.makeStatus(from: session, throttled: session.pendingState != nil, deduplicated: true)
        }
        session.lastDeliveredState = state
        session.lastDeliveredAt = nowMonotonic()
        if let pending = session.pendingState,
           pending.updatedAtEpochSeconds <= state.updatedAtEpochSeconds {
            session.pendingState = nil
        }
        activeSession = session
        return Self.makeStatus(from: session, throttled: session.pendingState != nil, deduplicated: false)
    }

    /// Handles a remote APNs push-to-end or user dismissal observed via `activity.activityStateUpdates`.
    @discardableResult
    public func handleRemoteActivityEnded(activityId: String) -> LiveActivityStatus? {
        guard let existing = activeSession, existing.activityId == activityId else {
            return nil
        }
        _ = invalidateGeneration()
        activeSession = nil
        clearPushToken(for: existing)
        return status()
    }

    /// Purges any cached ActivityKit push token owned by `pairingId` without affecting sibling pairings.
    public func clearPushToken(forPairingId pairingId: String) {
        let key = pairingId.lowercased()
        if let removed = latestPushTokensByPairing.removeValue(forKey: key) {
            pushTokenEventObserver?(.cleared(pairingId: key, instanceId: removed.instanceId))
        }
    }

    private func clearPushToken(for session: ActiveSession) {
        guard !session.attributes.isDemo else { return }
        if let pairingId = session.ownerPairingId {
            if latestPushTokensByPairing.removeValue(forKey: pairingId) != nil {
                pushTokenEventObserver?(.cleared(pairingId: pairingId, instanceId: session.ownerInstanceId))
            }
        } else if latestPushTokensByInstance.removeValue(forKey: session.ownerInstanceId) != nil {
            pushTokenEventObserver?(.cleared(pairingId: nil, instanceId: session.ownerInstanceId))
        }
    }

    /// Resolves the raw `ownerInstanceId` for a currently tracked `activityId` and records its push token.
    /// Drops late tokens arriving after `end` / `endForDisconnect` when no matching active session exists.
    public func recordPushToken(
        _ tokenData: Data,
        forActivityId activityId: String
    ) {
        guard let session = activeSession,
              session.activityId == activityId,
              !session.attributes.isDemo else {
            if let inflight = inFlightStart, !inflight.isDemo, !tokenData.isEmpty, tokenData.count <= 256 {
                if pendingStartPushTokens.count >= 4 {
                    pendingStartPushTokens.removeAll()
                }
                pendingStartPushTokens[activityId] = tokenData
            }
            return
        }
        recordPushToken(tokenData, forInstanceId: session.ownerInstanceId, pairingId: session.ownerPairingId)
    }

    /// Records a raw ActivityKit push token from `activity.pushTokenUpdates` and notifies native observers.
    public func recordPushToken(_ tokenData: Data, forInstanceId instanceId: String, pairingId: String? = nil) {
        guard !tokenData.isEmpty, tokenData.count <= 256 else { return }
        let trimmed = instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              trimmed != ImpromptuLiveActivityLimits.demoInstanceId,
              Identifiers.isValidInstanceId(trimmed) else {
            return
        }
        let hex = Self.hexEncode(tokenData)
        if let canonicalPairing = pairingId.flatMap({ Identifiers.parsePairingId($0)?.canonical }) {
            guard latestPushTokensByPairing[canonicalPairing]?.tokenHex != hex else { return }
            latestPushTokensByPairing[canonicalPairing] = (trimmed, hex)
            pushTokenObserver?(trimmed, hex)
            pushTokenEventObserver?(.updated(pairingId: canonicalPairing, instanceId: trimmed, tokenHex: hex))
            return
        }
        guard latestPushTokensByInstance[trimmed] != hex else { return }
        latestPushTokensByInstance[trimmed] = hex
        pushTokenObserver?(trimmed, hex)
        pushTokenEventObserver?(.updated(pairingId: nil, instanceId: trimmed, tokenHex: hex))
    }

    /// Ends orphaned Live Activities left behind by a prior app session when no activity is tracked.
    public func reconcileOnLaunch() async {
        guard driver.isSupported() else {
            _ = invalidateGeneration()
            if let existing = activeSession {
                activeSession = nil
                clearPushToken(for: existing)
            }
            return
        }
        if !driver.areActivitiesEnabled() {
            _ = invalidateGeneration()
            if let existing = activeSession {
                activeSession = nil
                clearPushToken(for: existing)
                await driver.end(activityId: existing.activityId, finalState: nil, dismissal: .immediate)
            }
            await driver.endAllStale(excludingActivityId: nil)
            return
        }
        // Preserve any concurrent in-flight start if none is currently committed.
        if inFlightStart != nil && activeSession == nil {
            return
        }
        await driver.endAllStale(excludingActivityId: activeSession?.activityId)
    }

    /// Handles changes from `ActivityAuthorizationInfo.activityEnablementUpdates`.
    public func handleAuthorizationChanged(enabled: Bool) async -> LiveActivityStatus {
        if !enabled {
            // Bump generation unconditionally so any suspended `driver.start` aborts and self-ends on resume.
            _ = invalidateGeneration()
            if let existing = activeSession {
                activeSession = nil
                clearPushToken(for: existing)
                await driver.end(activityId: existing.activityId, finalState: nil, dismissal: .immediate)
            }
        }
        return status()
    }

    /// Returns the host-global status snapshot (for native Zone A UI; never throws).
    public func status() -> LiveActivityStatus {
        let supported = driver.isSupported()
        let enabled = supported && driver.areActivitiesEnabled()
        guard supported, enabled, let session = activeSession else {
            return LiveActivityStatus(supported: supported, enabled: enabled, active: false)
        }
        return Self.makeStatus(from: session, throttled: session.pendingState != nil, deduplicated: false)
    }

    /// Returns the raw `ownerInstanceId` of the active non-Demo session, or `nil` when inactive or in Demo Mode.
    public func activeLiveOwnerInstanceId() -> String? {
        guard let session = activeSession, !session.attributes.isDemo else {
            return nil
        }
        return session.ownerInstanceId
    }

    /// Returns the status snapshot strictly scoped to `(instanceId, isDemo)` so a warm background
    /// Zone B instance can never observe another instance's or Demo Mode's active state or counts.
    public func status(forInstanceId instanceId: String, isDemo: Bool) -> LiveActivityStatus {
        scopedStatus(status(), ownerKey: Self.ownerKey(for: instanceId, isDemo: isDemo), isDemo: isDemo)
    }

    /// Dispatches a validated `live_activity.v1` bridge envelope scoped to the calling instance.
    public func handleBridgeEnvelope(
        _ envelope: BridgeEnvelope,
        instanceId: String,
        defaultWorkspaceLabel: String,
        isDemoContext: Bool,
        capabilityEnabled: Bool
    ) async throws -> JSONValue {
        let request = try LiveActivityBridgeRequest.decode(
            envelope,
            capabilityEnabled: capabilityEnabled,
            isDemoContext: isDemoContext
        )
        let result = await dispatch(
            request,
            instanceId: instanceId,
            defaultWorkspaceLabel: defaultWorkspaceLabel,
            isDemoContext: isDemoContext
        )
        return result.toJSONValue()
    }

    /// Executes a decoded `LiveActivityBridgeRequest` and scopes the returned status strictly to
    /// the calling `(instanceId, isDemoContext)`.
    public func dispatch(
        _ request: LiveActivityBridgeRequest,
        instanceId: String,
        defaultWorkspaceLabel: String,
        isDemoContext: Bool,
        pairingId: String? = nil
    ) async -> LiveActivityStatus {
        let callerOwner = Self.ownerKey(for: instanceId, isDemo: isDemoContext)
        let raw: LiveActivityStatus
        switch request {
        case .getStatus:
            raw = await refreshAuthorizationAndStatus()
        case let .sync(syncReq):
            raw = await sync(
                snapshot: syncReq.snapshot,
                instanceId: callerOwner,
                workspaceLabel: syncReq.workspaceLabel ?? defaultWorkspaceLabel,
                isDemo: isDemoContext,
                endWhenIdle: syncReq.endWhenIdle,
                pairingId: isDemoContext ? nil : pairingId
            )
        case let .end(reason, immediate):
            raw = await end(
                instanceId: callerOwner,
                isDemo: isDemoContext,
                reason: reason,
                explicitImmediate: immediate
            )
        case let .startDemo(label):
            guard isDemoContext else {
                return status(forInstanceId: callerOwner, isDemo: false)
            }
            raw = await startDemo(workspaceLabel: label ?? defaultWorkspaceLabel)
        case .stepDemo:
            guard isDemoContext else {
                return status(forInstanceId: callerOwner, isDemo: false)
            }
            raw = await stepDemo(defaultWorkspaceLabel: defaultWorkspaceLabel)
        case .stopDemo:
            guard isDemoContext else {
                return status(forInstanceId: callerOwner, isDemo: false)
            }
            raw = await stopDemo()
        }
        return scopedStatus(raw, ownerKey: callerOwner, isDemo: isDemoContext)
    }

    /// Starts or updates the Live Activity from a `ChromeSummarySnapshot` with deduplication & throttling.
    public func sync(
        snapshot: ChromeSummarySnapshot,
        instanceId: String,
        workspaceLabel: String?,
        isDemo: Bool = false,
        endWhenIdle: Bool = false,
        pairingId: String? = nil
    ) async -> LiveActivityStatus {
        guard await ensureAuthorized() != nil else {
            return LiveActivityStatus(
                supported: driver.isSupported(),
                enabled: false,
                active: false
            )
        }

        let owner = Self.ownerKey(for: instanceId, isDemo: isDemo)
        if !isDemo && owner.isEmpty {
            return status()
        }
        let attributes = ImpromptuActivityAttributes(
            instanceId: owner,
            workspaceLabel: workspaceLabel,
            isDemo: isDemo
        )
        let currentDate = nowDate()
        let currentMono = nowMonotonic()
        let epochSeconds = Int64(currentDate.timeIntervalSince1970.rounded(.towardZero))
        let nextState = snapshot.makeContentState(
            instanceId: attributes.instanceId,
            isDemo: isDemo,
            updatedAtEpochSeconds: epochSeconds
        )

        let canonicalPairing = isDemo ? nil : pairingId.flatMap { Identifiers.parsePairingId($0)?.canonical }

        // End cleanly when an active session returns to idle and `endWhenIdle` is set.
        if nextState.phase == .idle, endWhenIdle {
            if let existing = activeSession,
               Self.matchesOwner(existing, ownerKey: owner, isDemo: isDemo, pairingId: canonicalPairing) {
                _ = invalidateGeneration()
                activeSession = nil
                clearPushToken(for: existing)
                await driver.end(activityId: existing.activityId, finalState: nextState, dismissal: .immediate)
            } else if let inflight = inFlightStart,
                      inflight.isDemo == isDemo,
                      (isDemo || inflight.ownerInstanceId == owner) {
                _ = invalidateGeneration()
            }
            return status()
        }

        if let existing = activeSession,
           Self.matchesOwner(existing, ownerKey: owner, isDemo: isDemo, pairingId: canonicalPairing) {
            // Check ActivityKit's 4 KiB budget against the live session's persisted attributes.
            guard let byteCount = try? existing.attributes.encodedPayloadByteCount(with: nextState),
                  byteCount <= configuration.maxPayloadBytes else {
                return status()
            }
            // Leaving scripted Demo steps when an explicit live sync arrives on the Demo instance.
            return await commitAndDeliverUpdate(
                expectedGeneration: existing.generation,
                nextState: nextState,
                demoStepIndex: nil,
                bypassThrottle: false,
                currentDate: currentDate,
                currentMono: currentMono
            )
        }

        // Enforce ActivityKit's 4 KiB payload ceiling before starting a new session.
        guard let byteCount = try? attributes.encodedPayloadByteCount(with: nextState),
              byteCount <= configuration.maxPayloadBytes else {
            return status()
        }

        // Do not spawn a brand-new Dynamic Island for a purely idle/offline workspace with zero work.
        guard snapshot.shouldAutoStart || snapshot.isCompleted else {
            return status()
        }

        return await startReplacingExisting(
            ownerInstanceId: owner,
            ownerPairingId: canonicalPairing,
            attributes: attributes,
            state: nextState,
            demoStepIndex: nil,
            currentDate: currentDate,
            currentMono: currentMono
        )
    }

    /// Convenience helper ingesting a raw SSE `chrome_summary` `JSONValue`.
    public func applyChromeSummary(
        _ payload: JSONValue,
        instanceId: String,
        workspaceLabel: String?,
        isDemo: Bool = false,
        headline: String? = nil,
        activeForm: String? = nil,
        endWhenIdle: Bool = false
    ) async throws -> LiveActivityStatus {
        let snapshot = try ChromeSummarySnapshot.fromChromeSummaryJSON(
            payload,
            headline: headline,
            activeForm: activeForm
        )
        return await sync(
            snapshot: snapshot,
            instanceId: instanceId,
            workspaceLabel: workspaceLabel,
            isDemo: isDemo,
            endWhenIdle: endWhenIdle
        )
    }

    /// Starts the local Demo Mode Dynamic Island simulation at step 0 (zero APNs or remote host needed).
    public func startDemo(workspaceLabel: String? = nil) async -> LiveActivityStatus {
        guard await ensureAuthorized() != nil else {
            return LiveActivityStatus(supported: driver.isSupported(), enabled: false, active: false)
        }
        let step = DemoLiveActivityScenario.step(at: 0)
        let attributes = ImpromptuActivityAttributes(
            instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
            workspaceLabel: workspaceLabel ?? ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
            isDemo: true
        )
        let currentDate = nowDate()
        let currentMono = nowMonotonic()
        let state = step.snapshot.makeContentState(
            instanceId: attributes.instanceId,
            isDemo: true,
            updatedAtEpochSeconds: Int64(currentDate.timeIntervalSince1970.rounded(.towardZero))
        )
        guard let bytes = try? attributes.encodedPayloadByteCount(with: state),
              bytes <= configuration.maxPayloadBytes else {
            return status()
        }
        return await startReplacingExisting(
            ownerInstanceId: ImpromptuLiveActivityLimits.demoInstanceId,
            attributes: attributes,
            state: state,
            demoStepIndex: step.index,
            currentDate: currentDate,
            currentMono: currentMono
        )
    }

    /// Advances the local Demo Mode simulation to the next stage (or starts at step 0 when inactive,
    /// unless `onlyIfDemoActive == true` as used by background auto-cycle timers so a timer tick can
    /// never clobber a real instance's Live Activity).
    public func stepDemo(
        defaultWorkspaceLabel: String? = nil,
        onlyIfDemoActive: Bool = false
    ) async -> LiveActivityStatus {
        guard await ensureAuthorized() != nil else {
            return LiveActivityStatus(supported: driver.isSupported(), enabled: false, active: false)
        }
        guard let existing = activeSession, existing.attributes.isDemo else {
            if onlyIfDemoActive {
                return status()
            }
            return await startDemo(workspaceLabel: defaultWorkspaceLabel)
        }
        let nextIndex = ((existing.demoStepIndex ?? 0) + 1) % DemoLiveActivityScenario.steps.count
        let step = DemoLiveActivityScenario.step(at: nextIndex)
        let currentDate = nowDate()
        let currentMono = nowMonotonic()
        let nextState = step.snapshot.makeContentState(
            instanceId: existing.attributes.instanceId,
            isDemo: true,
            updatedAtEpochSeconds: Int64(currentDate.timeIntervalSince1970.rounded(.towardZero))
        )
        guard let bytes = try? existing.attributes.encodedPayloadByteCount(with: nextState),
              bytes <= configuration.maxPayloadBytes else {
            return status()
        }
        return await commitAndDeliverUpdate(
            expectedGeneration: existing.generation,
            nextState: nextState,
            demoStepIndex: step.index,
            bypassThrottle: true,
            currentDate: currentDate,
            currentMono: currentMono
        )
    }

    /// Immediately ends and dismisses any active (or in-flight) Demo Mode Live Activity.
    public func stopDemo() async -> LiveActivityStatus {
        if let existing = activeSession, existing.attributes.isDemo {
            _ = invalidateGeneration()
            activeSession = nil
            await driver.end(activityId: existing.activityId, finalState: nil, dismissal: .immediate)
            return status()
        }
        if let inflight = inFlightStart, inflight.isDemo {
            _ = invalidateGeneration()
        }
        return await refreshAuthorizationAndStatus()
    }

    /// Seconds until a throttled pending update becomes eligible for delivery, or `nil` if none pending.
    public func pendingFlushDelaySeconds() -> TimeInterval? {
        guard let session = activeSession, let pending = session.pendingState else {
            return nil
        }
        let requiredInterval = pending.isUrgentEscalation(from: session.lastDeliveredState)
            ? configuration.urgentMinUpdateIntervalSeconds
            : configuration.minUpdateIntervalSeconds
        let elapsed = max(0, nowMonotonic() - session.lastDeliveredAt)
        return max(0, requiredInterval - elapsed)
    }

    /// Flushes a coalesced throttled update if its cooldown elapsed (or unconditionally when `force == true`,
    /// such as right before the app enters background).
    public func flushPending(force: Bool = false) async -> LiveActivityStatus {
        guard await ensureAuthorized() != nil else {
            return LiveActivityStatus(supported: driver.isSupported(), enabled: false, active: false)
        }
        guard var session = activeSession, let pending = session.pendingState else {
            return status()
        }
        let currentMono = nowMonotonic()
        let requiredInterval = pending.isUrgentEscalation(from: session.lastDeliveredState)
            ? configuration.urgentMinUpdateIntervalSeconds
            : configuration.minUpdateIntervalSeconds
        let elapsed = max(0, currentMono - session.lastDeliveredAt)
        guard force || elapsed >= requiredInterval else {
            return status()
        }

        let currentDate = nowDate()
        let staleDate = currentDate.addingTimeInterval(configuration.staleAfterSeconds)
        let activityId = session.activityId
        let generation = session.generation
        session.pendingState = nil
        session.lastDeliveredState = pending
        session.lastDeliveredAt = currentMono
        activeSession = session
        let delivered = await driver.update(
            activityId: activityId,
            state: pending,
            staleDate: staleDate,
            relevanceScore: pending.relevanceScore
        )
        if !delivered,
           let current = activeSession,
           current.generation == generation,
           current.activityId == activityId {
            _ = invalidateGeneration()
            activeSession = nil
        }
        return status()
    }

    /// Ends the active (or matching in-flight) Live Activity when matching `instanceId` and optional
    /// `isDemo` domain (or unconditionally when both are `nil`). When `instanceId` is provided with
    /// `isDemo == nil`, matches strictly non-Demo sessions (`stopDemo()` ends Demo Mode).
    public func end(
        instanceId: String? = nil,
        isDemo: Bool? = nil,
        reason: LiveActivityEndReason = .user,
        explicitImmediate: Bool? = nil
    ) async -> LiveActivityStatus {
        let trimmedTarget = instanceId?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveIsDemo: Bool? = isDemo ?? (trimmedTarget != nil ? false : nil)

        if reason == .disconnect, let trimmedTarget, !trimmedTarget.isEmpty, effectiveIsDemo != true {
            latestPushTokensByInstance.removeValue(forKey: trimmedTarget)
        }

        guard let existing = activeSession else {
            if let inflight = inFlightStart,
               Self.matchesFilter(
                   ownerInstanceId: inflight.ownerInstanceId,
                   sessionIsDemo: inflight.isDemo,
                   targetInstanceId: trimmedTarget,
                   targetIsDemo: effectiveIsDemo
               ) {
                _ = invalidateGeneration()
            }
            return await refreshAuthorizationAndStatus()
        }

        guard Self.matchesFilter(
            ownerInstanceId: existing.ownerInstanceId,
            sessionIsDemo: existing.attributes.isDemo,
            targetInstanceId: trimmedTarget,
            targetIsDemo: effectiveIsDemo
        ) else {
            return await refreshAuthorizationAndStatus()
        }

        _ = invalidateGeneration()
        activeSession = nil
        clearPushToken(for: existing)
        let dismissal = reason.defaultDismissal(explicitImmediate: explicitImmediate)
        let finalState: ImpromptuActivityAttributes.ContentState?
        if reason == .completed {
            let latest = existing.pendingState ?? existing.lastDeliveredState
            if latest.phase == .completed {
                finalState = latest
            } else {
                let link = latest.validatedDeepLink ?? LiveActivityDeepLink.fallback(
                    instanceId: existing.attributes.instanceId,
                    isDemo: existing.attributes.isDemo,
                    view: .tasks
                )
                finalState = ImpromptuActivityAttributes.ContentState(
                    phase: .completed,
                    runningAgents: 0,
                    needsYouCount: 0,
                    activeTasks: 0,
                    headline: nil,
                    activeForm: nil,
                    progressPermille: ImpromptuLiveActivityLimits.progressScale,
                    deepLink: link,
                    updatedAtEpochSeconds: Int64(nowDate().timeIntervalSince1970.rounded(.towardZero))
                )
            }
        } else {
            finalState = nil
        }
        await driver.end(activityId: existing.activityId, finalState: finalState, dismissal: dismissal)
        return status()
    }

    /// Immediately ends and purges state on disconnect, sign-out, revocation, or global reset.
    /// Passing a non-nil `instanceId` disconnects strictly that live instance (never Demo Mode) and
    /// purges its cached push token even when no activity is currently running.
    public func endForDisconnect(instanceId: String? = nil) async {
        if let instanceId {
            let trimmed = instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                latestPushTokensByInstance.removeValue(forKey: trimmed)
            }
            _ = await end(
                instanceId: trimmed,
                isDemo: false,
                reason: .disconnect,
                explicitImmediate: true
            )
            return
        }
        _ = invalidateGeneration()
        latestPushTokensByInstance.removeAll()
        let removedPairings = latestPushTokensByPairing
        latestPushTokensByPairing.removeAll()
        for (pid, entry) in removedPairings {
            pushTokenEventObserver?(.cleared(pairingId: pid, instanceId: entry.instanceId))
        }
        if let existing = activeSession {
            activeSession = nil
            await driver.end(activityId: existing.activityId, finalState: nil, dismissal: .immediate)
        }
        if driver.isSupported(), inFlightStart == nil {
            await driver.endAllStale(excludingActivityId: activeSession?.activityId)
        }
    }

    /// Validates an incoming Dynamic Island / Lock Screen tap URL against the strict route allowlist.
    public nonisolated static func validateDeepLink(_ url: URL) -> LiveActivityDeepLink? {
        try? LiveActivityDeepLink.parse(url)
    }

    // MARK: - Private helpers

    private static func ownerKey(for rawInstanceId: String, isDemo: Bool) -> String {
        if isDemo {
            return ImpromptuLiveActivityLimits.demoInstanceId
        }
        return rawInstanceId.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func matchesOwner(
        _ session: ActiveSession,
        ownerKey: String,
        isDemo: Bool,
        pairingId: String? = nil
    ) -> Bool {
        guard session.attributes.isDemo == isDemo else { return false }
        if isDemo { return true }
        guard session.ownerInstanceId == ownerKey else { return false }
        if let pairingId, let existingPairing = session.ownerPairingId {
            return pairingId == existingPairing
        }
        return true
    }

    private static func matchesFilter(
        ownerInstanceId: String,
        sessionIsDemo: Bool,
        targetInstanceId: String?,
        targetIsDemo: Bool?
    ) -> Bool {
        if let targetIsDemo, sessionIsDemo != targetIsDemo {
            return false
        }
        if let targetInstanceId, !sessionIsDemo, ownerInstanceId != targetInstanceId {
            return false
        }
        return true
    }

    private static func makeStatus(
        from session: ActiveSession,
        throttled: Bool,
        deduplicated: Bool
    ) -> LiveActivityStatus {
        let effective = session.pendingState ?? session.lastDeliveredState
        return LiveActivityStatus(
            supported: true,
            enabled: true,
            active: true,
            isDemo: session.attributes.isDemo,
            demoStepIndex: session.demoStepIndex,
            phase: effective.phase,
            runningAgents: effective.runningAgents,
            needsYouCount: effective.needsYouCount,
            activeTasks: effective.activeTasks,
            throttled: throttled,
            deduplicated: deduplicated
        )
    }

    private func scopedStatus(
        _ raw: LiveActivityStatus,
        ownerKey: String,
        isDemo: Bool
    ) -> LiveActivityStatus {
        let supported = driver.isSupported()
        let enabled = supported && driver.areActivitiesEnabled()
        guard supported,
              enabled,
              let session = activeSession,
              Self.matchesOwner(session, ownerKey: ownerKey, isDemo: isDemo) else {
            return LiveActivityStatus(supported: supported, enabled: enabled, active: false)
        }
        if raw.active && raw.isDemo == isDemo {
            return raw
        }
        return Self.makeStatus(from: session, throttled: session.pendingState != nil, deduplicated: false)
    }

    @discardableResult
    private func invalidateGeneration() -> UInt64 {
        sessionGeneration &+= 1
        inFlightStart = nil
        pendingStartPushTokens.removeAll()
        return sessionGeneration
    }

    private func clearInFlightIfMatching(_ generation: UInt64) {
        if inFlightStart?.generation == generation {
            inFlightStart = nil
        }
    }

    private func ensureAuthorized() async -> Bool? {
        guard driver.isSupported(), driver.areActivitiesEnabled() else {
            _ = invalidateGeneration()
            if let existing = activeSession {
                activeSession = nil
                clearPushToken(for: existing)
                if driver.isSupported() {
                    await driver.end(activityId: existing.activityId, finalState: nil, dismissal: .immediate)
                }
            }
            return nil
        }
        return true
    }

    private func refreshAuthorizationAndStatus() async -> LiveActivityStatus {
        _ = await ensureAuthorized()
        return status()
    }

    private func startReplacingExisting(
        ownerInstanceId: String,
        ownerPairingId: String? = nil,
        attributes: ImpromptuActivityAttributes,
        state: ImpromptuActivityAttributes.ContentState,
        demoStepIndex: Int?,
        currentDate: Date,
        currentMono: TimeInterval
    ) async -> LiveActivityStatus {
        let generation = invalidateGeneration()
        inFlightStart = InFlightStart(
            ownerInstanceId: ownerInstanceId,
            isDemo: attributes.isDemo,
            generation: generation
        )
        if let previous = activeSession {
            activeSession = nil
            clearPushToken(for: previous)
            await driver.end(activityId: previous.activityId, finalState: nil, dismissal: .immediate)
        }
        // Abort cleanly if a newer start, disconnect/stop, or authorization drop ran during `driver.end`.
        guard sessionGeneration == generation,
              driver.isSupported(),
              driver.areActivitiesEnabled() else {
            clearInFlightIfMatching(generation)
            return status()
        }
        let staleDate = currentDate.addingTimeInterval(configuration.staleAfterSeconds)
        do {
            let activityId = try await driver.start(
                attributes: attributes,
                state: state,
                staleDate: staleDate,
                relevanceScore: state.relevanceScore
            )
            clearInFlightIfMatching(generation)
            // If superseded, disconnected, stopped, or revoked while `driver.start` was suspended,
            // tear down the orphaned activity immediately instead of overwriting current state.
            guard sessionGeneration == generation,
                  driver.isSupported(),
                  driver.areActivitiesEnabled() else {
                if driver.isSupported() {
                    await driver.end(activityId: activityId, finalState: nil, dismissal: .immediate)
                }
                return status()
            }
            let session = ActiveSession(
                activityId: activityId,
                ownerInstanceId: ownerInstanceId,
                ownerPairingId: ownerPairingId,
                generation: generation,
                attributes: attributes,
                lastDeliveredState: state,
                lastDeliveredAt: max(currentMono, nowMonotonic()),
                pendingState: nil,
                demoStepIndex: demoStepIndex
            )
            activeSession = session
            let earlyToken = pendingStartPushTokens.removeValue(forKey: activityId)
            pendingStartPushTokens.removeAll()
            if let earlyToken, !session.attributes.isDemo {
                recordPushToken(earlyToken, forInstanceId: session.ownerInstanceId, pairingId: session.ownerPairingId)
            }
            return Self.makeStatus(from: session, throttled: false, deduplicated: false)
        } catch {
            clearInFlightIfMatching(generation)
            return status()
        }
    }

    /// Commits any deduplication, throttling, or delivery state change onto `activeSession` *before*
    /// suspending across `driver.update`, so reentrant `sync`/`end`/`stopDemo`/revocation calls see
    /// up-to-date throttle timestamps and are never clobbered when `driver.update` resumes.
    private func commitAndDeliverUpdate(
        expectedGeneration: UInt64,
        nextState: ImpromptuActivityAttributes.ContentState,
        demoStepIndex: Int?,
        bypassThrottle: Bool,
        currentDate: Date,
        currentMono: TimeInterval
    ) async -> LiveActivityStatus {
        guard var session = activeSession, session.generation == expectedGeneration else {
            return status()
        }
        session.demoStepIndex = demoStepIndex

        // Deduplicate against currently delivered state (and clear any reverted pending update).
        if nextState.semanticKey == session.lastDeliveredState.semanticKey {
            session.pendingState = nil
            activeSession = session
            return Self.makeStatus(from: session, throttled: false, deduplicated: true)
        }

        let requiredInterval = nextState.isUrgentEscalation(from: session.lastDeliveredState)
            ? configuration.urgentMinUpdateIntervalSeconds
            : configuration.minUpdateIntervalSeconds
        let elapsed = max(0, currentMono - session.lastDeliveredAt)

        if !bypassThrottle && elapsed < requiredInterval {
            // Within cooldown: deduplicate if the queued pending update already matches `nextState`.
            let wasAlreadyQueued = session.pendingState?.semanticKey == nextState.semanticKey
            session.pendingState = nextState
            activeSession = session
            return Self.makeStatus(from: session, throttled: true, deduplicated: wasAlreadyQueued)
        }

        let staleDate = currentDate.addingTimeInterval(configuration.staleAfterSeconds)
        let activityId = session.activityId
        session.pendingState = nil
        session.lastDeliveredState = nextState
        session.lastDeliveredAt = currentMono
        activeSession = session

        let delivered = await driver.update(
            activityId: activityId,
            state: nextState,
            staleDate: staleDate,
            relevanceScore: nextState.relevanceScore
        )
        guard let current = activeSession,
              current.generation == expectedGeneration,
              current.activityId == activityId else {
            return status()
        }
        if !delivered {
            // Self-heal if the user dismissed the banner on the Lock Screen or iOS expired it.
            _ = invalidateGeneration()
            activeSession = nil
            return status()
        }
        guard driver.areActivitiesEnabled() else {
            return status()
        }
        return Self.makeStatus(from: current, throttled: current.pendingState != nil, deduplicated: false)
    }

    private static func hexEncode(_ data: Data) -> String {
        let digits: [UInt8] = Array("0123456789abcdef".utf8)
        var bytes: [UInt8] = []
        bytes.reserveCapacity(data.count * 2)
        for byte in data {
            bytes.append(digits[Int(byte >> 4)])
            bytes.append(digits[Int(byte & 0x0F)])
        }
        return String(decoding: bytes, as: UTF8.self)
    }
}

/// Capability-gated JavaScript contract descriptor for `window.ImpHost.liveActivity` (`live_activity.v1`).
public enum LiveActivityBridgeContract {
    public static let capability = ImpromptuLiveActivityLimits.capability
    public static let liveOperations: [String] = [
        LiveActivityBridgeOp.getStatus.rawValue,
        LiveActivityBridgeOp.sync.rawValue,
        LiveActivityBridgeOp.end.rawValue,
    ]
    public static let demoOperations: [String] = LiveActivityBridgeOp.allCases.map(\.rawValue)

    /// Returns the canonical `capabilities` list with `live_activity.v1` included iff `isSupported`.
    public static func capabilities(base: [String], isSupported: Bool) -> [String] {
        if isSupported {
            return base.contains(capability) ? base : base + [capability]
        }
        return base.filter { $0 != capability }
    }

    /// Decodes a `liveActivity.*` envelope into a validated `LiveActivityBridgeRequest`, failing closed
    /// when `live_activity.v1` is absent, cross-instance keys are present, or Demo-only ops are called
    /// outside Demo Mode.
    public static func decodeRequest(
        _ envelope: BridgeEnvelope,
        capabilityEnabled: Bool = true,
        isDemoContext: Bool = false
    ) throws -> LiveActivityBridgeRequest {
        try LiveActivityBridgeRequest.decode(
            envelope,
            capabilityEnabled: capabilityEnabled,
            isDemoContext: isDemoContext
        )
    }

    /// Generates the frozen `liveActivity: freeze({ ... }),` property entry designed to be spliced
    /// directly inside `ImpHostScripts.makeBootstrapScript`'s pre-`freeze({...})` `host` object literal
    /// (since `window.ImpHost` is `Object.freeze`d and `writable: false, configurable: false`), reusing
    /// its envelope sanitizer, `call(op, args)` transport, and structured reply-error decoding.
    public static func makeHostPropertySnippet(isDemoContext: Bool) -> String {
        let wrap = "((r) => freeze(r && typeof r === 'object' ? Object.assign({}, r) : {}))"
        var lines: [String] = [
            "liveActivity: freeze({",
            "  getStatus: () => call('\(LiveActivityBridgeOp.getStatus.rawValue)', {}).then(\(wrap)),",
            "  sync: (payload) => call('\(LiveActivityBridgeOp.sync.rawValue)', payload || {}).then(\(wrap)),",
            "  end: (opts) => call('\(LiveActivityBridgeOp.end.rawValue)', opts || {}).then(\(wrap)),",
        ]
        if isDemoContext {
            lines.append("  startDemo: (opts) => call('\(LiveActivityBridgeOp.startDemo.rawValue)', opts || {}).then(\(wrap)),")
            lines.append("  stepDemo: () => call('\(LiveActivityBridgeOp.stepDemo.rawValue)', {}).then(\(wrap)),")
            lines.append("  stopDemo: () => call('\(LiveActivityBridgeOp.stopDemo.rawValue)', {}).then(\(wrap)),")
        }
        lines.append("}),")
        return lines.joined(separator: "\n")
    }
}

/// Strictly classified incoming `impromptu://` host URL:
/// - All `impromptu://open...` URLs MUST satisfy `LiveActivityDeepLink` (or its strict
///   instance-less `impromptu://open?store=<id>[&...]` form: allowlisted
///   `needs_you|chat|tasks|flywheel|diff` views, strict `store` space ID, no `..`/leading-`.`,
///   no port/fragment/extra query keys, no secret-like tokens); rejected `impromptu://open` URLs
///   fail closed and never fall through to `ImpromptuURI.open`.
/// - `impromptu://action/{record,capture,search}` and `impromptu://share?id=<uuid>` resolve via
///   `NativeShortcutAction.parseActionURL` and `ShareIntakeURL.parse` (strict, fail-closed).
/// - `impromptu://pair` and `impromptu://auth/callback` continue to resolve via `ImpromptuURI.parse`.
public enum IncomingImpromptuURL: Equatable, Sendable {
    case openLiveActivity(LiveActivityDeepLink)
    case openStore(route: InstanceRoute)
    case shortcut(NativeShortcutAction)
    case share(id: String)
    case pair(rawURI: String)
    case authCallback

    public static func classify(
        _ url: URL,
        resolvedLiveActivity: LiveActivityDeepLink? = nil
    ) -> IncomingImpromptuURL? {
        if let link = resolvedLiveActivity ?? LiveActivityCoordinator.validateDeepLink(url) {
            return .openLiveActivity(link)
        }
        if let storeRoute = LiveActivityDeepLink.parseStoreOnlyRoute(url) {
            return .openStore(route: storeRoute)
        }
        if let shortcut = NativeShortcutAction.parseActionURL(url) {
            return .shortcut(shortcut)
        }
        if let shareId = ShareIntakeURL.parse(url) {
            return .share(id: shareId)
        }
        guard let parsed = try? ImpromptuURI.parse(url.absoluteString) else {
            return nil
        }
        switch parsed {
        case .open:
            return nil
        case let .pair(rawURI, _, _, _):
            return .pair(rawURI: rawURI)
        case .authCallback:
            return .authCallback
        }
    }
}

/// Host routing decision produced from a validated `impromptu://open?...` Dynamic Island or Lock Screen tap.
public enum LiveActivityDeepLinkResolution: Equatable, Sendable {
    case navigateActiveDemo(link: LiveActivityDeepLink, route: InstanceRoute)
    case openDemo(link: LiveActivityDeepLink, route: InstanceRoute)
    case navigateActiveInstance(pairingId: String, link: LiveActivityDeepLink, route: InstanceRoute)
    case openInstance(instance: SavedInstance, link: LiveActivityDeepLink, route: InstanceRoute)
    case chooseInstance(candidates: [SavedInstance], link: LiveActivityDeepLink, route: InstanceRoute)
    case rejected
}

/// Host routing decision produced from a validated instance-less `impromptu://open?store=<id>&...` link.
public enum StoreDeepLinkResolution: Equatable, Sendable {
    case navigateActiveInstance(pairingId: String, route: InstanceRoute)
    case openInstance(instance: SavedInstance, route: InstanceRoute)
    case chooseInstance(candidates: [SavedInstance], route: InstanceRoute)
    case rejected
}

/// Pure, boundary-validated router translating `impromptu://open?...` taps into Demo or paired Zone B
/// in-app navigation without ever forwarding external URLs into `WKWebView.load`.
public enum LiveActivityDeepLinkRouter {
    /// Validates `url` against the strict `LiveActivityDeepLink` allowlist and resolves the target action.
    public static func resolve(
        _ url: URL,
        registry: InstanceRegistry,
        activePairingId: String?,
        activeLiveOwnerInstanceId: String? = nil,
        isDemoActive: Bool
    ) -> LiveActivityDeepLinkResolution {
        guard let link = LiveActivityCoordinator.validateDeepLink(url) else {
            return .rejected
        }
        return resolve(
            link,
            registry: registry,
            activePairingId: activePairingId,
            activeLiveOwnerInstanceId: activeLiveOwnerInstanceId,
            isDemoActive: isDemoActive
        )
    }

    /// Resolves an already-validated `LiveActivityDeepLink` against the current Demo and Zone B registry state.
    public static func resolve(
        _ link: LiveActivityDeepLink,
        registry: InstanceRegistry,
        activePairingId: String?,
        activeLiveOwnerInstanceId: String? = nil,
        isDemoActive: Bool
    ) -> LiveActivityDeepLinkResolution {
        guard let route = try? link.toInstanceRoute() else {
            return .rejected
        }
        switch link.target {
        case .demo:
            return isDemoActive
                ? .navigateActiveDemo(link: link, route: route)
                : .openDemo(link: link, route: route)

        case let .instance(targetId):
            var matches = registry.instances(matchingInstanceId: targetId)
            // When a live instance's `instanceId` could not be placed verbatim on the Lock Screen and was
            // substituted with the reserved `"workspace"` placeholder, match strictly that active non-Demo owner.
            if matches.isEmpty,
               targetId == ImpromptuLiveActivityLimits.fallbackInstanceId,
               let owner = activeLiveOwnerInstanceId?.trimmingCharacters(in: .whitespacesAndNewlines),
               !owner.isEmpty,
               !LiveActivityDeepLink.isSafeNonDemoInstanceId(owner) {
                matches = registry.instances(matchingInstanceId: owner)
            }
            guard !matches.isEmpty else {
                return .rejected
            }
            matches = narrowToMatchingStoreMount(matches, store: link.store)
            let activeKey = isDemoActive ? nil : activePairingId?.lowercased()
            if let activeKey,
               let foreground = matches.first(where: { $0.pairingId.lowercased() == activeKey }) {
                return .navigateActiveInstance(pairingId: foreground.pairingId, link: link, route: route)
            }
            if matches.count == 1, let single = matches.first {
                return .openInstance(instance: single, link: link, route: route)
            }
            return .chooseInstance(candidates: matches, link: link, route: route)
        }
    }

    /// Resolves a validated instance-less `impromptu://open?store=<id>&...` route against paired
    /// Zone B instances, preferring any pairing mounted at `/stores/<id>`, then the active slot,
    /// then a sole saved server, or prompting when multiple saved servers match.
    public static func resolveStoreRoute(
        _ route: InstanceRoute,
        registry: InstanceRegistry,
        activePairingId: String?
    ) -> StoreDeepLinkResolution {
        guard let store = route.store,
              Identifiers.isValidSpaceId(store),
              !store.contains(".."),
              LiveActivityView(rawValue: route.view) != nil,
              !registry.instances.isEmpty else {
            return .rejected
        }
        let candidates = narrowToMatchingStoreMount(registry.instances, store: store)
        if let activeKey = activePairingId?.lowercased(),
           let foreground = candidates.first(where: { $0.pairingId.lowercased() == activeKey }) {
            return .navigateActiveInstance(pairingId: foreground.pairingId, route: route)
        }
        if candidates.count == 1, let single = candidates.first {
            return .openInstance(instance: single, route: route)
        }
        return .chooseInstance(candidates: candidates, route: route)
    }

    private static func narrowToMatchingStoreMount(
        _ instances: [SavedInstance],
        store: String?
    ) -> [SavedInstance] {
        guard let store, !store.isEmpty else { return instances }
        let expectedMount = "/stores/\(store)"
        let mounted = instances.filter { $0.handshake.storeMountPrefix == expectedMount }
        return mounted.isEmpty ? instances : mounted
    }

    /// Translates an allowlisted `LiveActivityDeepLink` into canonical Workbench query parameters
    /// (mapping `needs_you` directly onto the Tasks Global `filter=needs_you` queue, or the specific
    /// `chat` thread when `thread` is set), prepending `store` when present.
    public static func workbenchQueryItems(for link: LiveActivityDeepLink) -> [URLQueryItem] {
        var items: [URLQueryItem] = []
        if let store = link.store {
            items.append(URLQueryItem(name: "store", value: store))
        }
        switch link.view {
        case .needsYou:
            if let thread = link.thread, !thread.isEmpty {
                items.append(URLQueryItem(name: "view", value: LiveActivityView.chat.rawValue))
                if let channel = nonMainChannel(link.channel) {
                    items.append(URLQueryItem(name: "channel", value: channel))
                }
                items.append(URLQueryItem(name: "thread", value: thread))
                return items
            }
            items.append(contentsOf: [
                URLQueryItem(name: "view", value: LiveActivityView.tasks.rawValue),
                URLQueryItem(name: "tab", value: "global"),
                URLQueryItem(name: "filter", value: LiveActivityView.needsYou.rawValue),
            ])
            return items

        case .chat:
            items.append(URLQueryItem(name: "view", value: LiveActivityView.chat.rawValue))
            if let channel = nonMainChannel(link.channel) {
                items.append(URLQueryItem(name: "channel", value: channel))
            }
            if let thread = link.thread, !thread.isEmpty {
                items.append(URLQueryItem(name: "thread", value: thread))
            }
            return items

        case .tasks, .flywheel, .diff:
            items.append(URLQueryItem(name: "view", value: link.view.rawValue))
            return items
        }
    }

    /// Builds an in-scope Workbench entry URL anchored strictly to a trusted `NormalizedServerURL`
    /// (paired server or local loopback Demo origin) and allowlisted query parameters only.
    public static func workbenchEntryURL(
        for serverURL: NormalizedServerURL,
        link: LiveActivityDeepLink
    ) -> URL? {
        workbenchEntryURL(for: serverURL, queryItems: workbenchQueryItems(for: link))
    }

    /// Builds an in-scope Workbench entry URL from a trusted `NormalizedServerURL` and validated
    /// `InstanceRoute` when `route.view` matches one of the 5 allowlisted `LiveActivityView` routes.
    public static func workbenchEntryURL(
        for serverURL: NormalizedServerURL,
        route: InstanceRoute
    ) -> URL? {
        guard let view = LiveActivityView(rawValue: route.view),
              let link = try? LiveActivityDeepLink(
                  target: .demo,
                  view: view,
                  channel: route.channel,
                  thread: route.thread
              ) else {
            return nil
        }
        var items = workbenchQueryItems(for: link)
        if let store = route.store {
            guard Identifiers.isValidSpaceId(store) else { return nil }
            items.insert(URLQueryItem(name: "store", value: store), at: 0)
        }
        return workbenchEntryURL(for: serverURL, queryItems: items)
    }

    private static func workbenchEntryURL(
        for serverURL: NormalizedServerURL,
        queryItems: [URLQueryItem]
    ) -> URL? {
        guard var components = URLComponents(string: serverURL.baseURLString + "/") else {
            return nil
        }
        components.queryItems = queryItems
        guard let url = components.url, serverURL.allowsImpHost(for: url) else {
            return nil
        }
        return url
    }

    private static func nonMainChannel(_ channel: String?) -> String? {
        guard let channel, !channel.isEmpty, channel.lowercased() != "main" else {
            return nil
        }
        return channel
    }
}
