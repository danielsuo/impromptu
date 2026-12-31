import Foundation
#if canImport(ActivityKit) && os(iOS)
import ActivityKit
#endif

/// Canonical capability, budget, throttling, and privacy limits for iOS Dynamic Island
/// and Lock Screen Live Activities (`live_activity.v1`).
public enum ImpromptuLiveActivityLimits {
    /// Capability advertised on `window.ImpHost.capabilities` when Live Activity bridging is active.
    public static let capability = "live_activity.v1"
    /// Bundle-identifier suffix appended to `$(IMP_BUNDLE_IDENTIFIER)` for the WidgetKit target.
    public static let extensionBundleIdentifierSuffix = ".LiveActivity"
    /// Reserved `instance` token used by embedded offline Demo Mode Live Activity deep links.
    public static let demoInstanceId = "demo"
    /// Privacy-safe placeholder `instance` token used when a live instance identifier cannot be placed
    /// verbatim on the Lock Screen (for example when it exceeds token length or resembles a secret).
    public static let fallbackInstanceId = "workspace"
    /// Fallback workspace title when a label is empty or fully redacted.
    public static let defaultWorkspaceLabel = "Impromptu"
    /// Fallback workspace title for embedded Demo Mode simulations.
    public static let defaultDemoWorkspaceLabel = "Sudoku Demo"

    /// Maximum character lengths for Lock Screen / Dynamic Island fields (keeps total payload well below 4 KiB).
    public static let maxWorkspaceLabelLength = 48
    public static let maxHeadlineLength = 80
    public static let maxActiveFormLength = 96
    public static let maxDeepLinkBytes = 256
    public static let maxDeepLinkTokenLength = 64
    public static let maxRawInputLength = 1_024

    /// Clamped counter ceiling for agent, task, and Needs-You badges.
    public static let maxBadgeCount = 9_999
    /// Exact integer scale (`0...1_000`) for progress indicators to keep deduplication deterministic.
    public static let progressScale = 1_000

    /// Conservative UTF-8 JSON ceiling for `ImpromptuActivityAttributes` + `ContentState`
    /// (ActivityKit enforces a 4,096-byte hard ceiling across attributes and state combined).
    public static let maxActivityPayloadBytes = 3_584

    /// Minimum spacing between routine ActivityKit state updates to stay within system update budgets.
    public static let defaultMinUpdateIntervalSeconds: TimeInterval = 5.0
    /// Faster minimum spacing when `needsYouCount` increases or phase transitions into `.needsYou`.
    public static let urgentMinUpdateIntervalSeconds: TimeInterval = 1.5
    /// Horizon after which iOS marks an unrefreshed Live Activity as stale.
    public static let defaultStaleAfterSeconds: TimeInterval = 15.0 * 60.0
    /// Lock Screen retention window after a run reaches `.completed` before automatic dismissal.
    public static let completedDismissAfterSeconds: TimeInterval = 5.0 * 60.0
}

/// High-level swarm lifecycle phase rendered across Compact, Minimal, Expanded, and Lock Screen views.
public enum LiveActivityPhase: String, Codable, Hashable, Sendable, CaseIterable {
    case running
    case needsYou = "needs_you"
    case idle
    case completed
    case offline

    /// Default target view when a status update does not supply an explicit allowlisted route.
    public var defaultView: LiveActivityView {
        switch self {
        case .needsYou:
            return .needsYou
        case .running, .completed:
            return .tasks
        case .idle, .offline:
            return .chat
        }
    }

    /// Concise status caption rendered on the Expanded Island and Lock Screen card.
    public var statusCaption: String {
        switch self {
        case .running:
            return "Running"
        case .needsYou:
            return "Needs You"
        case .idle:
            return "Standing by"
        case .completed:
            return "Completed"
        case .offline:
            return "Offline"
        }
    }

    /// One-tap call-to-action button label on the Expanded Island and Lock Screen card.
    public func primaryActionLabel(for view: LiveActivityView) -> String {
        if self == .needsYou || view == .needsYou {
            return "Review Needs You"
        }
        switch view {
        case .needsYou:
            return "Review Needs You"
        case .tasks:
            return self == .completed ? "View Summary" : "Open Tasks"
        case .chat:
            return "Open Chat"
        case .flywheel:
            return "Open Flywheel"
        case .diff:
            return "Review Diff"
        }
    }

    /// Structured, privacy-safe fallback headline derived strictly from phase and counts.
    public func defaultHeadline(runningAgents: Int, needsYouCount: Int, activeTasks: Int) -> String {
        switch self {
        case .needsYou:
            let count = max(1, needsYouCount)
            return count == 1 ? "1 item needs your input" : "\(count) items need your input"
        case .running:
            if runningAgents > 0 && activeTasks > 0 {
                let agentNoun = runningAgents == 1 ? "agent" : "agents"
                let taskNoun = activeTasks == 1 ? "task" : "tasks"
                return "\(runningAgents) \(agentNoun) running across \(activeTasks) \(taskNoun)"
            }
            if runningAgents > 0 {
                return runningAgents == 1 ? "1 agent running" : "\(runningAgents) agents running"
            }
            if activeTasks > 0 {
                return activeTasks == 1 ? "1 active task in progress" : "\(activeTasks) active tasks in progress"
            }
            return "Workspace active"
        case .completed:
            return "Active tasks completed"
        case .offline:
            return "Connection paused"
        case .idle:
            return "All clear"
        }
    }
}

/// Strict allowlist of in-app views reachable from Dynamic Island and Lock Screen taps.
public enum LiveActivityView: String, Codable, Hashable, Sendable, CaseIterable {
    case needsYou = "needs_you"
    case chat
    case tasks
    case flywheel
    case diff
}

/// Validation failures for `LiveActivityDeepLink` parsing and construction.
public enum LiveActivityDeepLinkError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidURL
    case forbiddenScheme(String)
    case forbiddenAction(String)
    case forbiddenComponent(String)
    case invalidTarget
    case disallowedView(String)
    case invalidRouteToken(String)
    case redactedToken(String)
    case exceedsMaxBytes

    public var description: String {
        switch self {
        case .invalidURL:
            return "Live Activity deep link is malformed."
        case let .forbiddenScheme(scheme):
            return "Live Activity deep link rejected scheme '\(scheme)'."
        case let .forbiddenAction(action):
            return "Live Activity deep link rejected action '\(action)'."
        case let .forbiddenComponent(name):
            return "Live Activity deep link forbids '\(name)'."
        case .invalidTarget:
            return "Live Activity deep link requires a valid instance identifier."
        case let .disallowedView(view):
            return "Live Activity deep link view '\(view)' is not in the allowlist."
        case let .invalidRouteToken(field):
            return "Live Activity deep link parameter '\(field)' is invalid."
        case let .redactedToken(field):
            return "Live Activity deep link parameter '\(field)' looks like sensitive material."
        case .exceedsMaxBytes:
            return "Live Activity deep link exceeds \(ImpromptuLiveActivityLimits.maxDeepLinkBytes) bytes."
        }
    }
}

/// Strictly validated `impromptu://open?instance=<id>&view=<allowlisted>[&channel=...][&thread=...]`
/// deep link generated for WidgetKit taps and verified before dispatching via `ImpHost` (never passed
/// raw to `WKWebView.load`).
public struct LiveActivityDeepLink: Equatable, Hashable, Codable, Sendable {
    public enum Target: Equatable, Hashable, Codable, Sendable {
        case instance(String)
        case demo

        public var instanceIdentifier: String {
            switch self {
            case let .instance(id):
                return id
            case .demo:
                return ImpromptuLiveActivityLimits.demoInstanceId
            }
        }

        public var isDemo: Bool {
            if case .demo = self { return true }
            return false
        }
    }

    public let target: Target
    public let view: LiveActivityView
    public let channel: String?
    public let thread: String?
    public let store: String?

    private static let allowedQueryKeys: Set<String> = ["instance", "store", "view", "channel", "thread"]

    public init(
        target: Target,
        view: LiveActivityView,
        channel: String? = nil,
        thread: String? = nil,
        store: String? = nil
    ) throws {
        let normalizedTarget: Target
        switch target {
        case .demo:
            normalizedTarget = .demo
        case let .instance(rawId):
            let trimmed = rawId.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed == ImpromptuLiveActivityLimits.demoInstanceId {
                normalizedTarget = .demo
            } else {
                guard Self.isSafeIdentifier(trimmed, allowColon: true) else {
                    throw LiveActivityDeepLinkError.invalidTarget
                }
                guard !LiveActivityRedactor.looksLikeSecretToken(trimmed) else {
                    throw LiveActivityDeepLinkError.redactedToken("instance")
                }
                normalizedTarget = .instance(trimmed)
            }
        }

        let normalizedChannel = try Self.validateOptionalToken(channel, field: "channel")
        let normalizedThread = try Self.validateOptionalToken(thread, field: "thread")
        let normalizedStore = try Self.validateOptionalStore(store)

        self.target = normalizedTarget
        self.view = view
        self.channel = normalizedChannel
        self.thread = normalizedThread
        self.store = normalizedStore

        guard urlString.utf8.count <= ImpromptuLiveActivityLimits.maxDeepLinkBytes,
              url != nil else {
            throw LiveActivityDeepLinkError.exceedsMaxBytes
        }
    }

    private init(validatedTarget: Target, view: LiveActivityView) {
        self.target = validatedTarget
        self.view = view
        self.channel = nil
        self.thread = nil
        self.store = nil
    }

    /// Returns `true` when `raw` is a Lock-Screen-safe non-Demo instance identifier (reserving `"demo"`
    /// exclusively for Demo Mode, rejecting `.`/`..`/traversal, and rejecting secret-like tokens).
    public static func isSafeNonDemoInstanceId(_ raw: String) -> Bool {
        guard raw != ImpromptuLiveActivityLimits.demoInstanceId,
              isSafeIdentifier(raw, allowColon: true),
              Identifiers.isValidInstanceId(raw),
              !LiveActivityRedactor.looksLikeSecretToken(raw) else {
            return false
        }
        return true
    }

    /// Safe fallback link guaranteed to succeed while keeping Demo and non-Demo targets strictly disjoint.
    public static func fallback(
        instanceId: String,
        isDemo: Bool,
        view: LiveActivityView
    ) -> LiveActivityDeepLink {
        if isDemo {
            return LiveActivityDeepLink(validatedTarget: .demo, view: view)
        }
        let trimmed = instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
        if isSafeNonDemoInstanceId(trimmed),
           let link = try? LiveActivityDeepLink(target: .instance(trimmed), view: view),
           link.target != .demo {
            return link
        }
        return LiveActivityDeepLink(
            validatedTarget: .instance(ImpromptuLiveActivityLimits.fallbackInstanceId),
            view: view
        )
    }

    /// Canonical `impromptu://open?...` string with deterministic query ordering.
    public var urlString: String {
        var components = URLComponents()
        components.scheme = ImpromptuConstants.urlScheme
        components.host = "open"
        var items: [URLQueryItem] = [
            URLQueryItem(name: "instance", value: target.instanceIdentifier),
        ]
        if let store {
            items.append(URLQueryItem(name: "store", value: store))
        }
        items.append(URLQueryItem(name: "view", value: view.rawValue))
        if let channel {
            items.append(URLQueryItem(name: "channel", value: channel))
        }
        if let thread {
            items.append(URLQueryItem(name: "thread", value: thread))
        }
        components.queryItems = items
        return components.string ?? "\(ImpromptuConstants.urlScheme)://open?instance=demo&view=\(view.rawValue)"
    }

    public var url: URL? {
        URL(string: urlString)
    }

    /// Converts to the structured `InstanceRoute` delivered over `ImpHost.lifecycle.onDeepLink`.
    public func toInstanceRoute() throws -> InstanceRoute {
        try InstanceRoute(view: view.rawValue, channel: channel, thread: thread, store: store)
    }

    public static func parse(_ url: URL) throws -> LiveActivityDeepLink {
        try parse(url.absoluteString)
    }

    /// Parses and validates an incoming `impromptu://open?...` URL against the strict view allowlist.
    /// When `store` is supplied and `view` is omitted, defaults `view` to `.chat` (matching Zone A).
    public static func parse(_ raw: String) throws -> LiveActivityDeepLink {
        let params = try parseOpenQueryParams(raw)
        guard let rawInstance = params["instance"], !rawInstance.isEmpty else {
            throw LiveActivityDeepLinkError.invalidTarget
        }
        let view = try resolveView(from: params, allowDefaultChat: params["store"] != nil)
        let target: Target = rawInstance == ImpromptuLiveActivityLimits.demoInstanceId
            ? .demo
            : .instance(rawInstance)
        return try LiveActivityDeepLink(
            target: target,
            view: view,
            channel: params["channel"],
            thread: params["thread"],
            store: params["store"]
        )
    }

    /// Parses and validates an instance-less `impromptu://open?store=<id>[&view=...][&channel=...][&thread=...]`
    /// URL using the exact same strict `LiveActivityDeepLink` grammar and view allowlist.
    public static func parseStoreOnlyRoute(_ url: URL) -> InstanceRoute? {
        do {
            let params = try parseOpenQueryParams(url.absoluteString)
            guard params["instance"] == nil,
                  let rawStore = params["store"],
                  let store = try validateOptionalStore(rawStore) else {
                return nil
            }
            let view = try resolveView(from: params, allowDefaultChat: true)
            let channel = try validateOptionalToken(params["channel"], field: "channel")
            let thread = try validateOptionalToken(params["thread"], field: "thread")
            return try InstanceRoute(
                view: view.rawValue,
                channel: channel,
                thread: thread,
                store: store
            )
        } catch {
            return nil
        }
    }

    private static func resolveView(
        from params: [String: String],
        allowDefaultChat: Bool
    ) throws -> LiveActivityView {
        guard let rawView = params["view"] else {
            if allowDefaultChat {
                return .chat
            }
            throw LiveActivityDeepLinkError.disallowedView("")
        }
        guard !rawView.isEmpty else {
            throw LiveActivityDeepLinkError.disallowedView("")
        }
        guard let view = LiveActivityView(rawValue: rawView) else {
            throw LiveActivityDeepLinkError.disallowedView(rawView)
        }
        return view
    }

    private static func parseOpenQueryParams(_ raw: String) throws -> [String: String] {
        guard !raw.isEmpty else {
            throw LiveActivityDeepLinkError.invalidURL
        }
        guard raw.utf8.count <= ImpromptuLiveActivityLimits.maxDeepLinkBytes else {
            throw LiveActivityDeepLinkError.exceedsMaxBytes
        }
        for scalar in raw.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value >= 0x7F {
                throw LiveActivityDeepLinkError.invalidURL
            }
        }
        let lowerRaw = raw.lowercased()
        if lowerRaw.contains("%2f")
            || lowerRaw.contains("%5c")
            || lowerRaw.contains("%2e")
            || lowerRaw.contains("%00")
            || raw.contains("\\")
            || raw.contains("#") {
            throw LiveActivityDeepLinkError.forbiddenComponent("encoded_path_or_fragment")
        }

        guard let components = URLComponents(string: raw),
              let rawScheme = components.scheme else {
            throw LiveActivityDeepLinkError.invalidURL
        }
        let scheme = rawScheme.lowercased()
        guard scheme == ImpromptuConstants.urlScheme else {
            throw LiveActivityDeepLinkError.forbiddenScheme(scheme)
        }
        if components.user != nil || components.password != nil {
            throw LiveActivityDeepLinkError.forbiddenComponent("userinfo")
        }
        if components.port != nil {
            throw LiveActivityDeepLinkError.forbiddenComponent("port")
        }
        if components.fragment != nil {
            throw LiveActivityDeepLinkError.forbiddenComponent("fragment")
        }

        let action = (components.host ?? "").lowercased()
        guard action == "open" else {
            throw LiveActivityDeepLinkError.forbiddenAction(action)
        }
        guard components.path.isEmpty || components.path == "/" else {
            throw LiveActivityDeepLinkError.forbiddenAction("open\(components.path)")
        }

        guard let queryItems = components.queryItems, !queryItems.isEmpty else {
            throw LiveActivityDeepLinkError.invalidTarget
        }
        var params: [String: String] = [:]
        params.reserveCapacity(queryItems.count)
        for item in queryItems {
            guard allowedQueryKeys.contains(item.name) else {
                throw LiveActivityDeepLinkError.forbiddenComponent(item.name)
            }
            guard params[item.name] == nil else {
                throw LiveActivityDeepLinkError.forbiddenComponent("duplicate_\(item.name)")
            }
            guard let value = item.value, !value.isEmpty else {
                throw LiveActivityDeepLinkError.invalidRouteToken(item.name)
            }
            params[item.name] = value
        }

        return params
    }

    private static func validateOptionalStore(_ raw: String?) throws -> String? {
        guard let raw else { return nil }
        guard Identifiers.isValidSpaceId(raw),
              !raw.contains("..") else {
            throw LiveActivityDeepLinkError.invalidRouteToken("store")
        }
        guard !LiveActivityRedactor.looksLikeSecretToken(raw) else {
            throw LiveActivityDeepLinkError.redactedToken("store")
        }
        return raw
    }

    private static func validateOptionalToken(_ raw: String?, field: String) throws -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return nil }
        guard isSafeIdentifier(trimmed, allowColon: false) else {
            throw LiveActivityDeepLinkError.invalidRouteToken(field)
        }
        guard !LiveActivityRedactor.looksLikeSecretToken(trimmed) else {
            throw LiveActivityDeepLinkError.redactedToken(field)
        }
        return trimmed
    }

    private static func isSafeIdentifier(_ value: String, allowColon: Bool) -> Bool {
        guard !value.isEmpty,
              value.utf8.count <= ImpromptuLiveActivityLimits.maxDeepLinkTokenLength,
              !value.contains(".."),
              !value.hasPrefix("."),
              allowColon ? Identifiers.isValidInstanceId(value) : Identifiers.isValidVersionToken(value) else {
            return false
        }
        return true
    }
}

/// Deterministic Lock Screen privacy sanitizer that strips control/bidi characters, redacts
/// tokens, auth headers, URLs, emails, and filesystem paths, and enforces strict length caps.
public enum LiveActivityRedactor {
    public static let redactedPlaceholder = "[redacted]"
    public static let pathPlaceholder = "[path]"

    private struct Rule: @unchecked Sendable {
        let regex: NSRegularExpression
        let replacement: String
    }

    private static let ruleSpecs: [(String, NSRegularExpression.Options, String)] = [
        // PEM envelopes (private keys, certificates, tokens).
        (
            "-----BEGIN [A-Z0-9 ]+-----[\\s\\S]*?(?:-----END [A-Z0-9 ]+-----|$)",
            [],
            redactedPlaceholder
        ),
        // HTTP Cookie and Set-Cookie headers including all chained `; name=value` and `; attribute` items.
        (
            "\\b(?:set-cookie|cookie)\\s*:\\s*[^\\s;,=]+(?:=(?:\"[^\"]*\"|[^\\s;,\"]*))?(?:\\s*;\\s*(?:expires\\s*=\\s*[A-Za-z]{3},\\s*[^;]+|[A-Za-z0-9_!#$%&'*+.^`|~-]+(?:=(?:\"[^\"]*\"|[^\\s;,\"]*))?))*",
            [.caseInsensitive],
            redactedPlaceholder
        ),
        // HTTP Authorization / API-key headers (including comma-chained Digest/OAuth/Signature params and Negotiate/NTLM tokens).
        (
            "\\b(?:proxy-authorization|authorization|x-api-key|x-auth-token|x-csrf-token)\\s*:\\s*(?:(?:digest|oauth|hoba|mutual|negotiate|aws4-hmac-sha256|signature|hmac)\\s+[A-Za-z0-9_.-]+\\s*=\\s*(?:\"(?:\\\\.|[^\"\\\\])*\"|[^\\s,;\"]+)(?:\\s*,\\s*[A-Za-z0-9_.-]+\\s*=\\s*(?:\"(?:\\\\.|[^\"\\\\])*\"|[^\\s,;\"]+))*|(?:(?:bearer|basic|token|negotiate|ntlm)\\s+)?[^\\s,;]+)",
            [.caseInsensitive],
            redactedPlaceholder
        ),
        // Standalone Bearer credentials.
        (
            "\\bbearer\\s+[A-Za-z0-9._~+/=-]{6,}",
            [.caseInsensitive],
            redactedPlaceholder
        ),
        // Standalone Basic base64 credentials (case-sensitive base64 body so prose like "Basic layout" is preserved).
        (
            "\\b(?i:basic)\\s+(?=[A-Za-z0-9+/]{4,}={0,2}(?:[^A-Za-z0-9+/=]|$))(?:[A-Za-z0-9+/]*[0-9+/][A-Za-z0-9+/]*={0,2}|[A-Za-z0-9+/]+={1,2}|[A-Za-z0-9+/]*[a-z][A-Z][A-Za-z0-9+/]*={0,2})",
            [],
            redactedPlaceholder
        ),
        // Key=value or key:value secret assignments (including imp_ui_auth and imp_ui_session cookies).
        (
            "\\b(?:access_token|refresh_token|id_token|auth_token|api[_-]?token|relay_token|csrf[_-]?token|revoke_secret|imp_ui_auth|imp_ui_session|imp_[a-z0-9_]*_(?:auth|session|token|key|secret)|api[_-]?key|client_secret|private[_-]?key|secret|password|passwd|session[_-]?token|session[_-]?id|token)\\s*[:=]\\s*[\"']?[^\\s\"',;)\\]}]+[\"']?",
            [.caseInsensitive],
            redactedPlaceholder
        ),
        // JSON Web Tokens (header.payload[.signature]).
        (
            "\\beyJ[A-Za-z0-9_-]{6,}\\.[A-Za-z0-9_-]{6,}(?:\\.[A-Za-z0-9_-]*)?",
            [],
            redactedPlaceholder
        ),
        // Common API/provider/session token prefixes.
        (
            "\\b(?:sk-[A-Za-z0-9_-]{8,}|gh[pousr]_[A-Za-z0-9_]{10,}|github_pat_[A-Za-z0-9_]{10,}|xox[baprs]-[A-Za-z0-9-]{8,}|AIza[0-9A-Za-z_-]{16,}|AKIA[0-9A-Z]{16}|imp_[A-Za-z0-9_-]{10,})",
            [],
            redactedPlaceholder
        ),
        // Full scheme:// URIs (including impromptu://pair?... pairing codes, https://, wss://, ssh://, file://).
        (
            "\\b[A-Za-z][A-Za-z0-9+.-]{1,31}://[^\\s)\\]}\"',;]+",
            [],
            redactedPlaceholder
        ),
        // Scheme-less user:password@host credentials.
        (
            "\\b[A-Za-z0-9._%+-]+:[^\\s@'\";,]{2,}@[A-Za-z0-9.-]+",
            [],
            redactedPlaceholder
        ),
        // Email addresses (PII).
        (
            "\\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\\.[A-Za-z]{2,}\\b",
            [],
            redactedPlaceholder
        ),
        // Home-relative, Windows drive, and Unix / double-slash absolute filesystem & repository paths.
        (
            "(?:^|(?<=[\\s(\\[{\"'`=:]))~(?:/[A-Za-z0-9._@+-]+)+/?",
            [],
            pathPlaceholder
        ),
        (
            "\\b[A-Za-z]:\\\\(?:[^\\s\\\\/:*?\"<>|]+\\\\)*[^\\s\\\\/:*?\"<>|]+",
            [],
            pathPlaceholder
        ),
        (
            "(?:^|(?<=[\\s(\\[{\"'`=:]))/{1,2}(?:Users|home|var|private|tmp|etc|opt|root|srv|mnt|Volumes)(?:/[^\\s)\\]}\"',;]*)?",
            [],
            pathPlaceholder
        ),
        (
            "(?:^|(?<=[\\s(\\[{\"'`=:]))/{1,2}(?:[A-Za-z0-9._-]+/)+[A-Za-z0-9._-]+/?",
            [],
            pathPlaceholder
        ),
        // High-entropy hex digests/seeds (>= 32 hex chars) and opaque base64url secrets (>= 40 chars).
        (
            "\\b[0-9a-fA-F]{32,}\\b",
            [],
            redactedPlaceholder
        ),
        (
            "(?<![A-Za-z0-9])[A-Za-z0-9+/_-]{40,}={0,2}(?![A-Za-z0-9])",
            [],
            redactedPlaceholder
        ),
        // Collapse adjacent redaction markers produced by compound headers/assignments.
        (
            "(?:\\[redacted\\](?:[\\s,;]+\\[redacted\\])+)",
            [],
            redactedPlaceholder
        ),
    ]

    private static let rules: [Rule] = ruleSpecs.compactMap { pattern, options, replacement in
        guard let regex = try? NSRegularExpression(pattern: pattern, options: options) else {
            return nil
        }
        return Rule(regex: regex, replacement: replacement)
    }

    /// Total number of declared Lock Screen redaction patterns (pinned equal to `compiledRuleCount` in tests).
    public static var expectedRuleCount: Int { ruleSpecs.count }
    /// Number of Lock Screen redaction patterns successfully compiled into `NSRegularExpression` instances.
    public static var compiledRuleCount: Int { rules.count }

    /// Returns `true` if a single route/instance token resembles a credential or opaque secret.
    public static func looksLikeSecretToken(_ token: String) -> Bool {
        let lower = token.lowercased()
        let forbiddenPrefixes = [
            "sk-", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_",
            "xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-", "imp_",
            "bearer:", "bearer_", "basic:", "token:", "secret:", "password:",
            "imp_ui_session",
        ]
        for prefix in forbiddenPrefixes where lower.hasPrefix(prefix) {
            return true
        }
        if token.hasPrefix("AIza") || token.hasPrefix("AKIA") {
            return true
        }
        if token.hasPrefix("eyJ") && token.contains(".") {
            return true
        }
        // Preserve canonical 36-char hyphenated UUIDs while rejecting >= 32 raw hex or >= 40 opaque tokens.
        if !Identifiers.isUUIDv4(token) {
            if token.utf8.count >= 32 && token.utf8.allSatisfy({ isASCIIHex($0) }) {
                return true
            }
            if token.utf8.count >= 40 {
                return true
            }
        }
        return false
    }

    /// Sanitizes a workspace or server alias for Lock Screen display.
    public static func sanitizeWorkspaceLabel(_ raw: String?, isDemo: Bool = false) -> String {
        let fallback = isDemo
            ? ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel
            : ImpromptuLiveActivityLimits.defaultWorkspaceLabel
        guard let cleaned = sanitizeOptional(
            raw,
            maxLength: ImpromptuLiveActivityLimits.maxWorkspaceLabelLength
        ) else {
            return fallback
        }
        return cleaned
    }

    /// Sanitizes a primary task or Needs-You summary headline, falling back to structured counts.
    public static func sanitizeHeadline(
        _ raw: String?,
        phase: LiveActivityPhase,
        runningAgents: Int,
        needsYouCount: Int,
        activeTasks: Int
    ) -> String {
        if let cleaned = sanitizeOptional(
            raw,
            maxLength: ImpromptuLiveActivityLimits.maxHeadlineLength
        ) {
            return cleaned
        }
        return truncate(
            phase.defaultHeadline(
                runningAgents: runningAgents,
                needsYouCount: needsYouCount,
                activeTasks: activeTasks
            ),
            maxLength: ImpromptuLiveActivityLimits.maxHeadlineLength
        )
    }

    /// Sanitizes an optional live `active_form` step line (returns `nil` when empty or pure redaction).
    public static func sanitizeActiveForm(_ raw: String?) -> String? {
        sanitizeOptional(raw, maxLength: ImpromptuLiveActivityLimits.maxActiveFormLength)
    }

    /// Sanitizes an optional text snippet, returning `nil` if nothing meaningful remains.
    public static func sanitizeOptional(_ raw: String?, maxLength: Int) -> String? {
        guard let raw, maxLength > 0 else { return nil }
        // Bound by Unicode scalar count (not grapheme clusters) so adversarial combining sequences stay O(1).
        let scalars = raw.unicodeScalars
        let boundedInput = scalars.count > ImpromptuLiveActivityLimits.maxRawInputLength
            ? String(scalars.prefix(ImpromptuLiveActivityLimits.maxRawInputLength))
            : raw
        var text = stripUnsafeScalarsAndCollapseWhitespace(boundedInput)
        guard !text.isEmpty else { return nil }

        for rule in rules {
            let range = NSRange(text.startIndex..<text.endIndex, in: text)
            text = rule.regex.stringByReplacingMatches(
                in: text,
                options: [],
                range: range,
                withTemplate: rule.replacement
            )
        }
        text = stripUnsafeScalarsAndCollapseWhitespace(text)
        guard !text.isEmpty, !isPlaceholderOnly(text) else {
            return nil
        }
        let truncated = truncate(text, maxLength: maxLength)
        return isPlaceholderOnly(truncated) ? nil : truncated
    }

    private static func isPlaceholderOnly(_ text: String) -> Bool {
        let stripped = text
            .replacingOccurrences(of: redactedPlaceholder, with: "")
            .replacingOccurrences(of: pathPlaceholder, with: "")
            .trimmingCharacters(in: CharacterSet.alphanumerics.inverted)
        return stripped.isEmpty
    }

    private static func stripUnsafeScalarsAndCollapseWhitespace(_ input: String) -> String {
        var out = String.UnicodeScalarView()
        out.reserveCapacity(min(input.unicodeScalars.count, ImpromptuLiveActivityLimits.maxRawInputLength))
        var pendingSpace = false
        var hasContent = false

        for scalar in input.unicodeScalars {
            let v = scalar.value
            // Drop bidi overrides/isolates, zero-width formatting, and non-whitespace controls.
            if (0x202A...0x202E).contains(v)
                || (0x2066...0x2069).contains(v)
                || (0x200B...0x200F).contains(v)
                || v == 0xFEFF
                || v == 0x00AD {
                continue
            }
            if CharacterSet.whitespacesAndNewlines.contains(scalar) {
                if hasContent { pendingSpace = true }
                continue
            }
            if v < 0x20 || (0x7F...0x9F).contains(v) {
                continue
            }
            if pendingSpace {
                out.append(" ")
                pendingSpace = false
            }
            out.append(scalar)
            hasContent = true
        }
        return String(out)
    }

    private static func truncate(_ text: String, maxLength: Int) -> String {
        let maxUTF8Bytes = maxLength * 4
        if text.count <= maxLength && text.utf8.count <= maxUTF8Bytes {
            return text
        }
        guard maxLength > 1 else {
            return String(text.prefix(max(0, maxLength)))
        }
        var prefix = String(text.prefix(maxLength - 1))
        while prefix.utf8.count > maxUTF8Bytes - 3, !prefix.isEmpty {
            prefix.removeLast()
        }
        // Avoid leaving a half-sliced `[redacted]` or `[path]` placeholder at the tail.
        if let openBracket = prefix.lastIndex(of: "[") {
            let suffix = prefix[openBracket...]
            if !suffix.contains("]") && (redactedPlaceholder.hasPrefix(suffix) || pathPlaceholder.hasPrefix(suffix)) {
                prefix = String(prefix[..<openBracket])
            }
        }
        let trimmed = prefix.trimmingCharacters(in: .whitespaces)
        return trimmed.isEmpty ? "" : "\(trimmed)…"
    }

    private static func isASCIIHex(_ byte: UInt8) -> Bool {
        (0x30...0x39).contains(byte) || (0x41...0x46).contains(byte) || (0x61...0x66).contains(byte)
    }
}

/// Shared ActivityKit attribute model compiled into both `Impromptu.app` and
/// `ImpromptuLiveActivityExtension.appex` via `ImpromptuIOSCore`.
public struct ImpromptuActivityAttributes: Codable, Hashable, Sendable {
    /// Fingerprint excluding `updatedAtEpochSeconds` so timestamp-only heartbeats deduplicate cleanly.
    public struct SemanticKey: Equatable, Hashable, Sendable {
        public let phase: LiveActivityPhase
        public let runningAgents: Int
        public let needsYouCount: Int
        public let activeTasks: Int
        public let headline: String
        public let activeForm: String?
        public let progressPermille: Int?
        public let deepLink: String
    }

    /// Dynamic Live Activity state sanitized at construction for Lock Screen & Dynamic Island rendering.
    public struct ContentState: Codable, Hashable, Sendable {
        public let phase: LiveActivityPhase
        public let runningAgents: Int
        public let needsYouCount: Int
        public let activeTasks: Int
        public let headline: String
        public let activeForm: String?
        public let progressPermille: Int?
        public let deepLink: String
        public let updatedAtEpochSeconds: Int64

        public init(
            phase: LiveActivityPhase,
            runningAgents: Int,
            needsYouCount: Int,
            activeTasks: Int = 0,
            headline: String? = nil,
            activeForm: String? = nil,
            progressPermille: Int? = nil,
            deepLink: LiveActivityDeepLink,
            updatedAtEpochSeconds: Int64
        ) {
            let clampedRunning = Self.clampCount(runningAgents)
            let clampedNeedsYou = Self.clampCount(needsYouCount)
            let clampedTasks = Self.clampCount(activeTasks)
            self.phase = phase
            self.runningAgents = clampedRunning
            self.needsYouCount = clampedNeedsYou
            self.activeTasks = clampedTasks
            self.headline = LiveActivityRedactor.sanitizeHeadline(
                headline,
                phase: phase,
                runningAgents: clampedRunning,
                needsYouCount: clampedNeedsYou,
                activeTasks: clampedTasks
            )
            self.activeForm = LiveActivityRedactor.sanitizeActiveForm(activeForm)
            if let progressPermille {
                self.progressPermille = min(
                    ImpromptuLiveActivityLimits.progressScale,
                    max(0, progressPermille)
                )
            } else {
                self.progressPermille = nil
            }
            self.deepLink = deepLink.urlString
            self.updatedAtEpochSeconds = max(0, updatedAtEpochSeconds)
        }

        public init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            let phase = try container.decode(LiveActivityPhase.self, forKey: .phase)
            let running = try container.decode(Int.self, forKey: .runningAgents)
            let needsYou = try container.decode(Int.self, forKey: .needsYouCount)
            let tasks = try container.decode(Int.self, forKey: .activeTasks)
            let rawHeadline = try container.decode(String.self, forKey: .headline)
            let rawActiveForm = try container.decodeIfPresent(String.self, forKey: .activeForm)
            let rawProgress = try container.decodeIfPresent(Int.self, forKey: .progressPermille)
            let rawDeepLink = try container.decode(String.self, forKey: .deepLink)
            let updatedAt = try container.decode(Int64.self, forKey: .updatedAtEpochSeconds)
            let link = (try? LiveActivityDeepLink.parse(rawDeepLink)) ?? LiveActivityDeepLink.fallback(
                instanceId: ImpromptuLiveActivityLimits.fallbackInstanceId,
                isDemo: false,
                view: phase.defaultView
            )
            self.init(
                phase: phase,
                runningAgents: running,
                needsYouCount: needsYou,
                activeTasks: tasks,
                headline: rawHeadline,
                activeForm: rawActiveForm,
                progressPermille: rawProgress,
                deepLink: link,
                updatedAtEpochSeconds: updatedAt
            )
        }

        public var semanticKey: SemanticKey {
            SemanticKey(
                phase: phase,
                runningAgents: runningAgents,
                needsYouCount: needsYouCount,
                activeTasks: activeTasks,
                headline: headline,
                activeForm: activeForm,
                progressPermille: progressPermille,
                deepLink: deepLink
            )
        }

        /// Clamped `0.0...1.0` fraction when determinate progress is available.
        public var progressFraction: Double? {
            guard let progressPermille else { return nil }
            let clamped = min(ImpromptuLiveActivityLimits.progressScale, max(0, progressPermille))
            return Double(clamped) / Double(ImpromptuLiveActivityLimits.progressScale)
        }

        /// Re-validates the encoded deep link before passing to WidgetKit `.widgetURL` / `Link`.
        public var validatedDeepLink: LiveActivityDeepLink? {
            try? LiveActivityDeepLink.parse(deepLink)
        }

        public var validatedDeepLinkURL: URL? {
            validatedDeepLink?.url
        }

        public var targetView: LiveActivityView {
            validatedDeepLink?.view ?? phase.defaultView
        }

        public var primaryActionLabel: String {
            phase.primaryActionLabel(for: targetView)
        }

        public var updatedAtDate: Date {
            Date(timeIntervalSince1970: TimeInterval(max(0, updatedAtEpochSeconds)))
        }

        /// Compact trailing counter string (`"99+"` cap keeps the pill legible beside the Island).
        public var compactCountText: String {
            if needsYouCount > 0 {
                return Self.formatCompactCount(needsYouCount)
            }
            if runningAgents > 0 {
                return Self.formatCompactCount(runningAgents)
            }
            if activeTasks > 0 {
                return Self.formatCompactCount(activeTasks)
            }
            return "0"
        }

        /// ActivityKit relevance score prioritizing Needs-You prompts when multiple activities run.
        public var relevanceScore: Double {
            if phase == .needsYou || needsYouCount > 0 {
                return 100.0
            }
            switch phase {
            case .needsYou:
                return 100.0
            case .running:
                return 75.0 + Double(min(runningAgents, 20))
            case .completed:
                return 40.0
            case .offline:
                return 25.0
            case .idle:
                return 15.0
            }
        }

        /// Returns `true` when transitioning from `previous` escalates user-attention urgency.
        public func isUrgentEscalation(from previous: ContentState) -> Bool {
            if needsYouCount > previous.needsYouCount {
                return true
            }
            if phase == .needsYou && previous.phase != .needsYou {
                return true
            }
            if phase == .completed && previous.phase != .completed {
                return true
            }
            return false
        }

        /// Quantizes a finite `0.0...1.0` progress ratio into `0...1_000` permille.
        public static func permille(fromFraction fraction: Double?) -> Int? {
            guard let fraction, fraction.isFinite else { return nil }
            let clamped = min(1.0, max(0.0, fraction))
            return Int((clamped * Double(ImpromptuLiveActivityLimits.progressScale)).rounded())
        }

        private static func clampCount(_ raw: Int) -> Int {
            min(ImpromptuLiveActivityLimits.maxBadgeCount, max(0, raw))
        }

        private static func formatCompactCount(_ value: Int) -> String {
            value > 99 ? "99+" : String(max(0, value))
        }
    }

    public let instanceId: String
    public let workspaceLabel: String
    public let isDemo: Bool

    public init(instanceId: String, workspaceLabel: String?, isDemo: Bool = false) {
        if isDemo {
            self.instanceId = ImpromptuLiveActivityLimits.demoInstanceId
        } else {
            let trimmed = instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
            self.instanceId = LiveActivityDeepLink.isSafeNonDemoInstanceId(trimmed)
                ? trimmed
                : ImpromptuLiveActivityLimits.fallbackInstanceId
        }
        self.workspaceLabel = LiveActivityRedactor.sanitizeWorkspaceLabel(workspaceLabel, isDemo: isDemo)
        self.isDemo = isDemo
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let rawInstanceId = try container.decode(String.self, forKey: .instanceId)
        let rawLabel = try container.decode(String.self, forKey: .workspaceLabel)
        let isDemo = try container.decode(Bool.self, forKey: .isDemo)
        self.init(instanceId: rawInstanceId, workspaceLabel: rawLabel, isDemo: isDemo)
    }

    /// Combined UTF-8 JSON size of attributes + dynamic state for ActivityKit's 4 KiB budget check.
    public func encodedPayloadByteCount(with state: ContentState) throws -> Int {
        let encoder = JSONEncoder()
        let attrBytes = try encoder.encode(self).count
        let stateBytes = try encoder.encode(state).count
        return attrBytes + stateBytes
    }
}

#if canImport(ActivityKit) && os(iOS)
extension ImpromptuActivityAttributes: ActivityAttributes {}
#endif

/// Normalized projection of Impromptu's SSE `chrome_summary` frame (supports both snake_case server
/// frames and camelCase `WireChromeSummary` client objects) into a Lock-Screen-safe `ContentState`.
public struct ChromeSummarySnapshot: Equatable, Sendable {
    public let runningAgents: Int
    public let needsYouCount: Int
    public let activeTasks: Int
    public let isOffline: Bool
    public let isCompleted: Bool
    public let headline: String?
    public let activeForm: String?
    public let progressPermille: Int?
    public let viewOverride: LiveActivityView?
    public let channel: String?
    public let thread: String?

    public init(
        runningAgents: Int,
        needsYouCount: Int,
        activeTasks: Int,
        isOffline: Bool = false,
        isCompleted: Bool = false,
        headline: String? = nil,
        activeForm: String? = nil,
        progressPermille: Int? = nil,
        viewOverride: LiveActivityView? = nil,
        channel: String? = nil,
        thread: String? = nil
    ) {
        self.runningAgents = min(ImpromptuLiveActivityLimits.maxBadgeCount, max(0, runningAgents))
        self.needsYouCount = min(ImpromptuLiveActivityLimits.maxBadgeCount, max(0, needsYouCount))
        self.activeTasks = min(ImpromptuLiveActivityLimits.maxBadgeCount, max(0, activeTasks))
        self.isOffline = isOffline
        self.isCompleted = isCompleted
        self.headline = headline
        self.activeForm = activeForm
        self.progressPermille = progressPermille.map {
            min(ImpromptuLiveActivityLimits.progressScale, max(0, $0))
        }
        self.viewOverride = viewOverride
        self.channel = channel
        self.thread = thread
    }

    public var phase: LiveActivityPhase {
        if isOffline {
            return .offline
        }
        if needsYouCount > 0 {
            return .needsYou
        }
        if runningAgents > 0 || activeTasks > 0 {
            return .running
        }
        if isCompleted {
            return .completed
        }
        return .idle
    }

    /// True when the swarm has meaningful live work or attention items worth starting an activity for.
    public var shouldAutoStart: Bool {
        needsYouCount > 0 || runningAgents > 0 || activeTasks > 0
    }

    /// Parses a `chrome_summary` JSON object (either server snake_case or client camelCase + `extras`).
    public static func fromChromeSummaryJSON(
        _ value: JSONValue,
        headline: String? = nil,
        activeForm: String? = nil,
        progressPermille: Int? = nil,
        isOffline: Bool = false,
        isCompleted: Bool = false,
        route: (view: LiveActivityView, channel: String?, thread: String?)? = nil
    ) throws -> ChromeSummarySnapshot {
        guard let obj = value.objectValue else {
            throw BridgeError.invalidArguments("chromeSummary must be a JSON object")
        }
        let extras = obj["extras"]?.objectValue

        let waitingForMe = try nonNegativeCount(obj, keys: ["waiting_for_me_count", "waitingForMeCount"])
        let waitingTotal = try nonNegativeCount(obj, keys: ["waiting_count", "waitingCount"])
        let waiting = waitingForMe ?? waitingTotal ?? 0
        let openApprovals = try nonNegativeCount(obj, keys: ["open_approvals", "openApprovals"]) ?? 0
        let flywheelNeedsYou = try nonNegativeCount(obj, keys: ["flywheel_needs_you", "flywheelNeedsYou"])
            ?? (try extras.flatMap { try nonNegativeCount($0, keys: ["flywheel_needs_you", "flywheelNeedsYou"]) })
            ?? 0
        let diffAttention = try nonNegativeCount(obj, keys: ["diff_attention", "diffAttention"])
            ?? (try extras.flatMap { try nonNegativeCount($0, keys: ["diff_attention", "diffAttention"]) })
            ?? 0

        let activeTasks = try nonNegativeCount(obj, keys: ["active_tasks", "activeTasks"]) ?? 0

        let agentsObj = obj["agents_counts"]?.objectValue
            ?? obj["agentsCounts"]?.objectValue
            ?? extras?["agents_counts"]?.objectValue
            ?? extras?["agentsCounts"]?.objectValue
        let workingAgents: Int
        if let agentsObj {
            workingAgents = try nonNegativeCount(agentsObj, keys: ["working"]) ?? 0
        } else {
            workingAgents = try nonNegativeCount(obj, keys: ["running_agents", "runningAgents"]) ?? 0
        }

        // Combine direct owner-facing attention items with saturating arithmetic.
        let needsYouTotal = min(
            ImpromptuLiveActivityLimits.maxBadgeCount,
            waiting + openApprovals + flywheelNeedsYou
        )

        // Infer the most actionable default view when no explicit route override is provided.
        let inferredView: LiveActivityView?
        if let route {
            inferredView = route.view
        } else if waiting > 0 || openApprovals > 0 {
            inferredView = .needsYou
        } else if flywheelNeedsYou > 0 {
            inferredView = .flywheel
        } else if workingAgents > 0 || activeTasks > 0 {
            inferredView = .tasks
        } else if diffAttention > 0 {
            inferredView = .diff
        } else {
            inferredView = nil
        }

        // Derive optional determinate progress from `tasks.stage_counts.done` (canonical server
        // `chrome_summary` layout) or `tasks.{done,completed}` over `tasks.total`, using raw
        // unclamped counts so totals above `maxBadgeCount` preserve accurate ratios.
        var resolvedProgress = progressPermille
        if resolvedProgress == nil, let tasksObj = obj["tasks"]?.objectValue {
            let stageCounts = tasksObj["stage_counts"]?.objectValue
                ?? tasksObj["stageCounts"]?.objectValue
            let rawDone = (stageCounts.flatMap { (try? rawNonNegativeCount($0, keys: ["done", "completed"])) ?? nil })
                ?? ((try? rawNonNegativeCount(tasksObj, keys: ["done", "completed"])) ?? nil)
            let rawTotal = (try? rawNonNegativeCount(tasksObj, keys: ["total"])) ?? nil
            if let rawDone, let rawTotal, rawTotal > 0 {
                let ratio = min(1.0, max(0.0, Double(rawDone) / Double(rawTotal)))
                resolvedProgress = ImpromptuActivityAttributes.ContentState.permille(fromFraction: ratio)
            }
        }

        let summaryHeadline = headline ?? obj["headline"]?.stringValue
        let summaryActiveForm = activeForm
            ?? obj["active_form"]?.stringValue
            ?? obj["activeForm"]?.stringValue

        return ChromeSummarySnapshot(
            runningAgents: workingAgents,
            needsYouCount: needsYouTotal,
            activeTasks: activeTasks,
            isOffline: isOffline,
            isCompleted: isCompleted,
            headline: summaryHeadline,
            activeForm: summaryActiveForm,
            progressPermille: resolvedProgress,
            viewOverride: inferredView,
            channel: route?.channel,
            thread: route?.thread
        )
    }

    /// Materializes a redacted `ContentState` with a validated `impromptu://open` deep link.
    public func makeContentState(
        instanceId: String,
        isDemo: Bool,
        updatedAtEpochSeconds: Int64
    ) -> ImpromptuActivityAttributes.ContentState {
        let resolvedPhase = phase
        let targetView = viewOverride ?? resolvedPhase.defaultView
        let deepLink: LiveActivityDeepLink
        if isDemo {
            deepLink = (try? LiveActivityDeepLink(
                target: .demo,
                view: targetView,
                channel: channel,
                thread: thread
            )) ?? LiveActivityDeepLink.fallback(
                instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
                isDemo: true,
                view: targetView
            )
        } else {
            let trimmed = instanceId.trimmingCharacters(in: .whitespacesAndNewlines)
            let safeId = LiveActivityDeepLink.isSafeNonDemoInstanceId(trimmed)
                ? trimmed
                : ImpromptuLiveActivityLimits.fallbackInstanceId
            deepLink = (try? LiveActivityDeepLink(
                target: .instance(safeId),
                view: targetView,
                channel: channel,
                thread: thread
            )) ?? LiveActivityDeepLink.fallback(
                instanceId: safeId,
                isDemo: false,
                view: targetView
            )
        }
        return ImpromptuActivityAttributes.ContentState(
            phase: resolvedPhase,
            runningAgents: runningAgents,
            needsYouCount: needsYouCount,
            activeTasks: activeTasks,
            headline: headline,
            activeForm: activeForm,
            progressPermille: progressPermille,
            deepLink: deepLink,
            updatedAtEpochSeconds: updatedAtEpochSeconds
        )
    }

    private static func rawNonNegativeCount(_ obj: [String: JSONValue], keys: [String]) throws -> Int64? {
        for key in keys {
            guard let raw = obj[key], !raw.isNull else { continue }
            guard let intVal = raw.safeInt64Value, intVal >= 0 else {
                throw BridgeError.invalidArguments("\(key) must be a non-negative integer")
            }
            return intVal
        }
        return nil
    }

    private static func nonNegativeCount(_ obj: [String: JSONValue], keys: [String]) throws -> Int? {
        guard let intVal = try rawNonNegativeCount(obj, keys: keys) else {
            return nil
        }
        return Int(min(Int64(ImpromptuLiveActivityLimits.maxBadgeCount), intVal))
    }
}
