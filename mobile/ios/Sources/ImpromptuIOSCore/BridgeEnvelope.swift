import Foundation

/// Errors raised when validating `impZoneA` or `imp-host-v1` frames, envelopes, or ops.
public enum BridgeError: Error, Equatable, Sendable, CustomStringConvertible {
    case unauthorizedFrame(String)
    case invalidEnvelope(String)
    case invalidJSON(JSONValidationError)
    case unknownOp(String)
    case invalidArguments(String)
    case crossInstanceHandleForbidden(String)
    case rateLimited
    case userActivationRequired
    case onlineRequired
    case invalidURL

    public var code: String {
        switch self {
        case .unauthorizedFrame: return "unauthorized_frame"
        case .invalidEnvelope, .invalidJSON, .unknownOp, .invalidArguments, .crossInstanceHandleForbidden:
            return "invalid_envelope"
        case .rateLimited: return "rate_limited"
        case .userActivationRequired: return "user_activation_required"
        case .onlineRequired: return "online_required"
        case .invalidURL: return "invalid_url"
        }
    }

    public var description: String {
        switch self {
        case let .unauthorizedFrame(reason): return "Bridge message rejected: \(reason)."
        case let .invalidEnvelope(reason): return "Invalid bridge envelope: \(reason)."
        case let .invalidJSON(err): return "Invalid bridge JSON: \(err)."
        case let .unknownOp(op): return "Unsupported bridge operation '\(op)'."
        case let .invalidArguments(reason): return "Invalid bridge arguments: \(reason)."
        case let .crossInstanceHandleForbidden(key): return "ImpHost forbids cross-instance parameter '\(key)'."
        case .rateLimited: return "Bridge rate limit exceeded."
        case .userActivationRequired: return "Operation requires a recent user gesture."
        case .onlineRequired: return "Operation requires an active network connection."
        case .invalidURL: return "Only http:// and https:// URLs without credentials are allowed."
        }
    }

    /// Formats a typed JSON rejection string for `WKScriptMessageHandlerWithReply`.
    public static func encodeReplyError(code: String, message: String) -> String {
        let payload = JSONValue.object([
            "code": .string(code),
            "message": .string(message),
        ])
        return (try? payload.encodeString()) ?? "{\"code\":\"bridge_error\",\"message\":\"Bridge error.\"}"
    }
}

/// Platform-portable snapshot of `WKFrameInfo` + current `WKWebView.url` verified on every message.
public struct FrameContext: Equatable, Sendable {
    public let isMainFrame: Bool
    public let securityOrigin: WebOrigin
    public let frameURL: URL?
    public let webViewURL: URL?

    public init(
        isMainFrame: Bool,
        securityOrigin: WebOrigin,
        frameURL: URL?,
        webViewURL: URL?
    ) {
        self.isMainFrame = isMainFrame
        self.securityOrigin = securityOrigin
        self.frameURL = frameURL
        self.webViewURL = webViewURL
    }
}

/// Origin, main-frame, `base_path`, and sandboxed-frame guards for Zone A and Zone B (§2.3, §4.4).
public enum FrameGuard {
    /// Allows strictly the `capacitor://localhost` main frame (Zone A).
    public static func verifyZoneA(_ context: FrameContext) throws {
        guard context.isMainFrame else {
            throw BridgeError.unauthorizedFrame("Zone A bridge is main-frame only")
        }
        let expected = WebOrigin(
            scheme: ImpromptuConstants.zoneAScheme,
            host: ImpromptuConstants.zoneAHost,
            port: nil
        )
        guard context.securityOrigin == expected else {
            throw BridgeError.unauthorizedFrame("Zone A origin mismatch")
        }
        guard let frameURL = context.frameURL,
              WebOrigin.from(url: frameURL) == expected else {
            throw BridgeError.unauthorizedFrame("Zone A frame URL mismatch")
        }
        if let webViewURL = context.webViewURL,
           WebOrigin.from(url: webViewURL) != expected {
            throw BridgeError.unauthorizedFrame("Zone A WebView URL mismatch")
        }
    }

    /// Allows strictly the main frame matching exact `(pairedOrigin, base_path)` and rejects
    /// `/widget_frame`, `/api/frame/{cap}`, opaque origins, and off-origin navigations (Zone B).
    public static func verifyZoneB(_ context: FrameContext, pairedServer: NormalizedServerURL) throws {
        guard context.isMainFrame else {
            throw BridgeError.unauthorizedFrame("ImpHost is main-frame only")
        }
        guard !context.securityOrigin.scheme.isEmpty,
              !context.securityOrigin.host.isEmpty,
              context.securityOrigin == pairedServer.origin else {
            throw BridgeError.unauthorizedFrame("ImpHost securityOrigin mismatch")
        }
        guard let frameURL = context.frameURL,
              pairedServer.allowsImpHost(for: frameURL) else {
            throw BridgeError.unauthorizedFrame("ImpHost frame URL outside paired base_path or sandboxed")
        }
        guard let webViewURL = context.webViewURL,
              pairedServer.allowsImpHost(for: webViewURL) else {
            throw BridgeError.unauthorizedFrame("ImpHost WebView URL outside paired base_path or sandboxed")
        }
    }

    /// Decides whether a Zone B main-frame navigation may proceed in-place.
    public static func allowsZoneBMainFrameNavigation(
        to url: URL,
        pairedServer: NormalizedServerURL
    ) -> Bool {
        pairedServer.allowsImpHost(for: url)
    }

    /// Decides whether a Zone A main-frame navigation may proceed (`allowNavigation: []`).
    public static func allowsZoneAMainFrameNavigation(to url: URL) -> Bool {
        let expected = WebOrigin(
            scheme: ImpromptuConstants.zoneAScheme,
            host: ImpromptuConstants.zoneAHost,
            port: nil
        )
        return WebOrigin.from(url: url) == expected
    }
}

/// Token-bucket rate limiter (30 calls/s burst 60; haptics 10/s, §4.4).
public struct TokenBucket: Equatable, Sendable {
    public let ratePerSecond: Double
    public let burst: Double
    private var tokens: Double
    private var lastRefill: TimeInterval?

    public init(ratePerSecond: Double, burst: Double) {
        self.ratePerSecond = max(0, ratePerSecond)
        self.burst = max(1, burst)
        self.tokens = max(1, burst)
        self.lastRefill = nil
    }

    public mutating func consume(now: TimeInterval, cost: Double = 1.0) -> Bool {
        if let lastRefill {
            let elapsed = max(0, now - lastRefill)
            tokens = min(burst, tokens + elapsed * ratePerSecond)
        }
        lastRefill = now
        guard tokens >= cost else { return false }
        tokens -= cost
        return true
    }
}

/// Native-side recent user activation gate for `openExternal`, `share.out`, and `clearShellCache`.
public struct UserActivationGate: Equatable, Sendable {
    public let windowSeconds: TimeInterval
    private var lastActivation: TimeInterval?

    public init(windowSeconds: TimeInterval = ImpromptuConstants.userActivationWindowSeconds) {
        self.windowSeconds = windowSeconds
    }

    public mutating func recordActivation(at now: TimeInterval) {
        lastActivation = now
    }

    public func isActive(at now: TimeInterval) -> Bool {
        guard let lastActivation else { return false }
        let elapsed = now - lastActivation
        return elapsed >= 0 && elapsed <= windowSeconds
    }

    /// Consumes a single transient activation so one tap cannot open a loop of external sheets.
    public mutating func consume(at now: TimeInterval) -> Bool {
        guard isActive(at: now) else { return false }
        lastActivation = nil
        return true
    }

    public mutating func reset() {
        lastActivation = nil
    }
}

/// Validated `{ v: 1, id, op, args }` JSON bridge envelope.
public struct BridgeEnvelope: Equatable, Sendable {
    public let version: Int
    public let id: String
    public let op: String
    public let args: [String: JSONValue]

    private static let allowedEnvelopeKeys: Set<String> = ["v", "id", "op", "args"]

    public static func parse(data: Data, rejectTier1Keys: Bool = true) throws -> BridgeEnvelope {
        let json: JSONValue
        do {
            json = try JSONValue.parse(
                data: data,
                maxBytes: ImpromptuConstants.maxEnvelopeBytes,
                maxDepth: ImpromptuConstants.maxEnvelopeDepth,
                rejectTier1Keys: rejectTier1Keys
            )
        } catch let err as JSONValidationError {
            throw BridgeError.invalidJSON(err)
        }
        return try fromJSONValue(json)
    }

    public static func parse(body: Any, rejectTier1Keys: Bool = true) throws -> BridgeEnvelope {
        let json: JSONValue
        do {
            json = try JSONValue.fromFoundation(
                body,
                maxBytes: ImpromptuConstants.maxEnvelopeBytes,
                maxDepth: ImpromptuConstants.maxEnvelopeDepth,
                rejectTier1Keys: rejectTier1Keys,
                verifyEncodedSize: true
            )
        } catch let err as JSONValidationError {
            throw BridgeError.invalidJSON(err)
        }
        return try fromJSONValue(json)
    }

    public static func fromJSONValue(_ value: JSONValue) throws -> BridgeEnvelope {
        guard let obj = value.objectValue else {
            throw BridgeError.invalidEnvelope("envelope must be a JSON object")
        }
        for key in obj.keys where !allowedEnvelopeKeys.contains(key) {
            throw BridgeError.invalidEnvelope("unexpected envelope key '\(key)'")
        }
        guard obj["v"]?.safeInt64Value == Int64(ImpromptuConstants.bridgeEnvelopeVersion) else {
            throw BridgeError.invalidEnvelope("expected v=1")
        }
        let id: String
        if let strId = obj["id"]?.stringValue,
           !strId.isEmpty,
           strId.utf8.count <= ImpromptuConstants.maxEnvelopeIdLength {
            id = strId
        } else if let intId = obj["id"]?.safeInt64Value, intId > 0 {
            id = String(intId)
        } else {
            throw BridgeError.invalidEnvelope("id must be a non-empty string or positive integer")
        }
        guard let op = obj["op"]?.stringValue, !op.isEmpty, op.utf8.count <= 64 else {
            throw BridgeError.invalidEnvelope("op must be a non-empty string")
        }
        guard let args = obj["args"]?.objectValue else {
            throw BridgeError.invalidEnvelope("args must be a JSON object")
        }
        return BridgeEnvelope(
            version: ImpromptuConstants.bridgeEnvelopeVersion,
            id: id,
            op: op,
            args: args
        )
    }
}

/// Typed `impZoneA` request matching `task-204`'s `ZoneAOpMap` 1:1.
public enum ZoneARequest: Equatable, Sendable {
    case registryLoad
    case registrySave(registry: InstanceRegistry)
    case serverProbe(baseURL: String, timeoutMs: Int?)
    case pairScanQR
    case pairExchange(
        pairingId: String,
        baseURL: NormalizedServerURL,
        expectedInstanceId: String,
        code: String,
        deviceLabel: String
    )
    case instanceOpen(pairingId: String, mode: InstanceOpenMode, route: InstanceRoute?)
    case instanceDisconnect(pairingId: String)
    case authOpenSSO(baseURL: NormalizedServerURL, pairingId: String?, oidc: Bool)
    case systemOpenExternal(url: URL)
    case systemReportIssue(pairingId: String?, baseURL: String?, summary: String)
    case biometricUnlock(reason: String)
    case demoOpen
    case demoReset
    case demoExit
    case uiBundleStatus
    case uiBundleCheck(manifestURL: String?)
    case uiBundleSetPinned(pinned: Bool)
    case uiBundleReset

    public static func decode(_ envelope: BridgeEnvelope) throws -> ZoneARequest {
        let args = envelope.args
        switch envelope.op {
        case "registry.load":
            return .registryLoad

        case "registry.save":
            guard let rawRegistry = args["registry"] else {
                throw BridgeError.invalidArguments("registry.save requires registry")
            }
            do {
                return .registrySave(registry: try InstanceRegistry.fromJSONValue(rawRegistry))
            } catch {
                throw BridgeError.invalidArguments("\(error)")
            }

        case "server.probe":
            guard let baseURL = args["baseUrl"]?.stringValue,
                  !baseURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw BridgeError.invalidArguments("server.probe requires baseUrl")
            }
            var timeoutMs: Int?
            if let rawTimeout = args["timeoutMs"], !rawTimeout.isNull {
                guard let value = rawTimeout.finiteDoubleValue, value > 0 else {
                    throw BridgeError.invalidArguments("server.probe timeoutMs must be positive")
                }
                timeoutMs = min(Int(value.rounded(.towardZero)), ImpromptuConstants.maxProbeTimeoutMs)
            }
            return .serverProbe(baseURL: baseURL, timeoutMs: timeoutMs)

        case "pair.scanQr":
            return .pairScanQR

        case "pair.exchange":
            guard let pairingRaw = args["pairingId"]?.stringValue,
                  let pairing = Identifiers.parsePairingId(pairingRaw) else {
                throw BridgeError.invalidArguments("pair.exchange requires UUIDv4 pairingId")
            }
            guard let baseURLRaw = args["baseUrl"]?.stringValue,
                  let serverURL = try? NormalizedServerURL.parse(baseURLRaw, requireExplicitScheme: true) else {
                throw BridgeError.invalidURL
            }
            guard let expectedInstanceId = args["expectedInstanceId"]?.stringValue,
                  Identifiers.isValidInstanceId(expectedInstanceId) else {
                throw BridgeError.invalidArguments("pair.exchange requires valid expectedInstanceId")
            }
            guard let code = args["code"]?.stringValue,
                  Identifiers.isValidPairingCodeInput(code) else {
                throw BridgeError.invalidArguments("pair.exchange requires a valid pairing code")
            }
            guard let deviceLabel = args["deviceLabel"]?.stringValue else {
                throw BridgeError.invalidArguments("pair.exchange requires deviceLabel")
            }
            return .pairExchange(
                pairingId: pairing.canonical,
                baseURL: serverURL,
                expectedInstanceId: expectedInstanceId,
                code: code.trimmingCharacters(in: .whitespacesAndNewlines),
                deviceLabel: deviceLabel.trimmingCharacters(in: .whitespacesAndNewlines)
            )

        case "instance.open":
            guard let pairingRaw = args["pairingId"]?.stringValue,
                  let pairing = Identifiers.parsePairingId(pairingRaw) else {
                throw BridgeError.invalidArguments("instance.open requires UUIDv4 pairingId")
            }
            let mode: InstanceOpenMode
            if let rawMode = args["mode"], !rawMode.isNull {
                guard let str = rawMode.stringValue, let parsed = InstanceOpenMode(rawValue: str) else {
                    throw BridgeError.invalidArguments("instance.open mode must be auto, online, or offline")
                }
                mode = parsed
            } else {
                mode = .auto
            }
            let route: InstanceRoute?
            if let rawRoute = args["route"], !rawRoute.isNull {
                do {
                    route = try InstanceRoute.fromJSONValue(rawRoute)
                } catch {
                    throw BridgeError.invalidArguments("\(error)")
                }
            } else {
                route = nil
            }
            return .instanceOpen(pairingId: pairing.canonical, mode: mode, route: route)

        case "instance.disconnect":
            guard let pairingRaw = args["pairingId"]?.stringValue,
                  let pairing = Identifiers.parsePairingId(pairingRaw) else {
                throw BridgeError.invalidArguments("instance.disconnect requires UUIDv4 pairingId")
            }
            return .instanceDisconnect(pairingId: pairing.canonical)

        case "auth.openSso":
            guard let baseURLRaw = args["baseUrl"]?.stringValue,
                  let serverURL = try? NormalizedServerURL.parse(baseURLRaw, requireExplicitScheme: false) else {
                throw BridgeError.invalidURL
            }
            var pairingId: String?
            if let rawPairing = args["pairingId"], !rawPairing.isNull {
                guard let str = rawPairing.stringValue,
                      let parsed = Identifiers.parsePairingId(str) else {
                    throw BridgeError.invalidArguments("auth.openSso pairingId must be UUIDv4")
                }
                pairingId = parsed.canonical
            }
            var oidc = false
            if let rawOidc = args["oidc"], !rawOidc.isNull {
                guard let flag = rawOidc.boolValue else {
                    throw BridgeError.invalidArguments("auth.openSso oidc must be boolean")
                }
                oidc = flag
            }
            return .authOpenSSO(baseURL: serverURL, pairingId: pairingId, oidc: oidc)

        case "system.openExternal":
            guard let rawURL = args["url"]?.stringValue,
                  let url = NormalizedServerURL.validateExternalURL(rawURL) else {
                throw BridgeError.invalidURL
            }
            return .systemOpenExternal(url: url)

        case "system.reportIssue":
            var pairingId: String?
            if let rawPairing = args["pairingId"], !rawPairing.isNull {
                guard let str = rawPairing.stringValue,
                      let parsed = Identifiers.parsePairingId(str) else {
                    throw BridgeError.invalidArguments("system.reportIssue pairingId must be UUIDv4")
                }
                pairingId = parsed.canonical
            }
            var baseURL: String?
            if let rawBase = args["baseUrl"], !rawBase.isNull {
                guard let str = rawBase.stringValue else {
                    throw BridgeError.invalidArguments("system.reportIssue baseUrl must be a string")
                }
                baseURL = str.trimmingCharacters(in: .whitespacesAndNewlines)
            }
            guard let summary = args["summary"]?.stringValue,
                  !summary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw BridgeError.invalidArguments("system.reportIssue requires non-empty summary")
            }
            return .systemReportIssue(
                pairingId: pairingId,
                baseURL: baseURL,
                summary: String(summary.trimmingCharacters(in: .whitespacesAndNewlines).prefix(8_000))
            )

        case "biometric.unlock":
            guard let reason = args["reason"]?.stringValue,
                  !reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw BridgeError.invalidArguments("biometric.unlock requires non-empty reason")
            }
            return .biometricUnlock(reason: String(reason.trimmingCharacters(in: .whitespacesAndNewlines).prefix(256)))

        case "demo.open":
            return .demoOpen

        case "demo.reset":
            return .demoReset

        case "demo.exit":
            return .demoExit

        case "uiBundle.status":
            return .uiBundleStatus

        case "uiBundle.check":
            var manifestURL: String?
            if let raw = args["manifestUrl"], !raw.isNull {
                guard let str = raw.stringValue, UIBundleManifest.isAllowedManifestURL(str) else {
                    throw BridgeError.invalidURL
                }
                manifestURL = str.trimmingCharacters(in: .whitespacesAndNewlines)
            }
            return .uiBundleCheck(manifestURL: manifestURL)

        case "uiBundle.setPinned":
            guard let pinned = args["pinned"]?.boolValue else {
                throw BridgeError.invalidArguments("uiBundle.setPinned requires boolean pinned")
            }
            return .uiBundleSetPinned(pinned: pinned)

        case "uiBundle.reset":
            return .uiBundleReset

        default:
            throw BridgeError.unknownOp(envelope.op)
        }
    }
}

/// Native -> Zone A `CustomEvent('imp:zone-a', { detail })` payloads matching `task-204`.
public enum ZoneANativeEvent: Equatable, Sendable {
    case registryUpdated(registry: InstanceRegistry, credentialPairingIds: [String])
    case instanceFallback(pairingId: String, reason: String, registry: InstanceRegistry)
    case pairURI(uri: String)
    case deepLink(instanceId: String, route: InstanceRoute)
    case demoExited
    case uiBundleUpdated(status: UIBundleStatus)

    public func toJSONValue() -> JSONValue {
        switch self {
        case let .registryUpdated(registry, credentialPairingIds):
            return .object([
                "type": .string("registry_updated"),
                "registry": registry.toJSONValue(),
                "credentialPairingIds": .array(credentialPairingIds.map { .string($0.lowercased()) }),
            ])
        case let .instanceFallback(pairingId, reason, registry):
            return .object([
                "type": .string("instance_fallback"),
                "pairingId": .string(pairingId.lowercased()),
                "reason": .string(reason),
                "registry": registry.toJSONValue(),
            ])
        case let .pairURI(uri):
            return .object([
                "type": .string("pair_uri"),
                "uri": .string(uri),
            ])
        case let .deepLink(instanceId, route):
            return .object([
                "type": .string("deep_link"),
                "instanceId": .string(instanceId),
                "route": route.toJSONValue(),
            ])
        case .demoExited:
            return .object([
                "type": .string("demo_exited"),
            ])
        case let .uiBundleUpdated(status):
            return .object([
                "type": .string("ui_bundle_updated"),
                "status": status.toJSONValue(),
            ])
        }
    }
}

public enum HapticKind: String, Equatable, Sendable {
    case selection
    case light
    case medium
    case success
    case error
}

public struct SafeInsets: Equatable, Sendable {
    public let top: Double
    public let right: Double
    public let bottom: Double
    public let left: Double
    public let keyboard: Double

    public static let zero = SafeInsets(top: 0, right: 0, bottom: 0, left: 0, keyboard: 0)

    public init(top: Double, right: Double, bottom: Double, left: Double, keyboard: Double) {
        self.top = top.isFinite ? max(0, top) : 0
        self.right = right.isFinite ? max(0, right) : 0
        self.bottom = bottom.isFinite ? max(0, bottom) : 0
        self.left = left.isFinite ? max(0, left) : 0
        self.keyboard = keyboard.isFinite ? max(0, keyboard) : 0
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "top": .double(top),
            "right": .double(right),
            "bottom": .double(bottom),
            "left": .double(left),
            "keyboard": .double(keyboard),
        ])
    }
}

public struct WarmReport: Equatable, Sendable {
    public let uiVersion: String
    public let assetManifestHash: String
    public let schemaVersion: Int64
    public let assetCount: Int
    public let decodedBytes: Int64

    public func toOfflineShellState(
        warmedAtMs: Int64,
        instanceId: String? = nil,
        principalHash: String? = nil
    ) throws -> OfflineShellState {
        try OfflineShellState(
            warmedUIVersion: uiVersion,
            assetManifestHash: assetManifestHash,
            schemaVersion: schemaVersion,
            warmedAtMs: warmedAtMs,
            assetCount: assetCount,
            decodedBytes: decodedBytes,
            needsRewarm: false,
            instanceId: instanceId,
            principalHash: principalHash
        )
    }
}

/// Typed Zone B `imp-host-v1` request (§4.4).
public enum ImpHostRequest: Equatable, Sendable {
    case authGetSessionState
    case authRefreshSession
    case authSignOut
    case pushGetStatus
    case pushEnable(mode: PushMode)
    case pushDisable
    case shareOut(title: String?, text: String?, url: URL?)
    case hapticsTrigger(kind: HapticKind)
    case offlineGetWarmPolicy
    case offlineReportWarm(WarmReport)
    case offlineReportShellState(status: ShellStateStatus, uiVersion: String?, reason: ShellStateReason?, bootGeneration: UInt64? = nil)
    case offlineReportQueuedCount(count: Int)
    case offlineClearShellCache
    case openExternal(url: URL)
    case openInstanceSwitcher

    private static let forbiddenCrossInstanceKeys: Set<String> = [
        "pairing_id",
        "pairingId",
        "instance_id",
        "instanceId",
    ]

    public var requiresUserActivation: Bool {
        switch self {
        case .openExternal, .shareOut, .offlineClearShellCache:
            return true
        default:
            return false
        }
    }

    public var requiresOnline: Bool {
        if case .offlineClearShellCache = self { return true }
        return false
    }

    public static func decode(_ envelope: BridgeEnvelope) throws -> ImpHostRequest {
        let args = envelope.args
        for key in args.keys where forbiddenCrossInstanceKeys.contains(key) {
            throw BridgeError.crossInstanceHandleForbidden(key)
        }
        switch envelope.op {
        case "auth.getSessionState":
            return .authGetSessionState
        case "auth.refreshSession":
            return .authRefreshSession
        case "auth.signOut":
            return .authSignOut
        case "push.getStatus":
            return .pushGetStatus
        case "push.enable":
            guard let raw = args["mode"]?.stringValue, let mode = PushMode(rawValue: raw) else {
                throw BridgeError.invalidArguments("push.enable mode must be 'e2ee' or 'wake'")
            }
            return .pushEnable(mode: mode)
        case "push.disable":
            return .pushDisable
        case "share.out":
            let title = try optionalString(args, key: "title", maxChars: 512)
            let text = try optionalString(args, key: "text", maxChars: 16_384)
            var url: URL?
            if let rawURL = try optionalString(args, key: "url", maxChars: 8_192), !rawURL.isEmpty {
                guard let valid = NormalizedServerURL.validateExternalURL(rawURL) else {
                    throw BridgeError.invalidURL
                }
                url = valid
            }
            guard title != nil || text != nil || url != nil else {
                throw BridgeError.invalidArguments("share.out requires title, text, or url")
            }
            return .shareOut(title: title, text: text, url: url)
        case "haptics.trigger":
            guard let raw = args["kind"]?.stringValue, let kind = HapticKind(rawValue: raw) else {
                throw BridgeError.invalidArguments("haptics.trigger kind is invalid")
            }
            return .hapticsTrigger(kind: kind)
        case "offline.getWarmPolicy":
            return .offlineGetWarmPolicy
        case "offline.reportWarm":
            guard let uiVersion = args["uiVersion"]?.stringValue,
                  Identifiers.isValidVersionToken(uiVersion) else {
                throw BridgeError.invalidArguments("offline.reportWarm uiVersion must match [A-Za-z0-9._-]{1,64}")
            }
            guard let manifestHash = args["assetManifestHash"]?.stringValue,
                  Identifiers.isValidVersionToken(manifestHash) else {
                throw BridgeError.invalidArguments("offline.reportWarm assetManifestHash must match [A-Za-z0-9._-]{1,64}")
            }
            guard let schemaVersion = args["schemaVersion"]?.safeInt64Value,
                  schemaVersion >= 1 else {
                throw BridgeError.invalidArguments("offline.reportWarm schemaVersion must be integer >= 1")
            }
            guard let assetCount = args["assetCount"]?.safeInt64Value,
                  assetCount >= 0,
                  assetCount <= Int64(ImpromptuConstants.maxOfflineShellAssets) else {
                throw BridgeError.invalidArguments("offline.reportWarm assetCount must be in 0...\(ImpromptuConstants.maxOfflineShellAssets)")
            }
            guard let decodedBytes = args["decodedBytes"]?.safeInt64Value,
                  decodedBytes >= 0,
                  decodedBytes <= ImpromptuConstants.maxOfflineShellDecodedBytes else {
                throw BridgeError.invalidArguments("offline.reportWarm decodedBytes must be in 0...\(ImpromptuConstants.maxOfflineShellDecodedBytes)")
            }
            return .offlineReportWarm(WarmReport(
                uiVersion: uiVersion,
                assetManifestHash: manifestHash,
                schemaVersion: schemaVersion,
                assetCount: Int(assetCount),
                decodedBytes: decodedBytes
            ))
        case "offline.reportShellState":
            guard let rawStatus = args["status"]?.stringValue,
                  let status = ShellStateStatus(rawValue: rawStatus) else {
                throw BridgeError.invalidArguments("offline.reportShellState status is invalid")
            }
            let uiVersion = try optionalString(args, key: "uiVersion", maxChars: 64)
            if let uiVersion, !Identifiers.isValidVersionToken(uiVersion) {
                throw BridgeError.invalidArguments("offline.reportShellState uiVersion is invalid")
            }
            var reason: ShellStateReason?
            if let rawReason = try optionalString(args, key: "reason", maxChars: 64) {
                guard let parsed = ShellStateReason(rawValue: rawReason) else {
                    throw BridgeError.invalidArguments("offline.reportShellState reason is invalid")
                }
                reason = parsed
            }
            var bootGeneration: UInt64?
            if let rawGen = args["bootGeneration"], !rawGen.isNull {
                guard let gen = rawGen.safeInt64Value, gen > 0 else {
                    throw BridgeError.invalidArguments("offline.reportShellState bootGeneration must be a positive integer")
                }
                bootGeneration = UInt64(gen)
            }
            return .offlineReportShellState(
                status: status,
                uiVersion: uiVersion,
                reason: reason,
                bootGeneration: bootGeneration
            )
        case "offline.reportQueuedCount":
            guard let rawCount = args["count"]?.finiteDoubleValue else {
                throw BridgeError.invalidArguments("offline.reportQueuedCount count must be a finite number")
            }
            let clamped = Int(min(max(rawCount.rounded(.towardZero), 0), Double(ImpromptuConstants.maxQueuedOutboxCount)))
            return .offlineReportQueuedCount(count: clamped)
        case "offline.clearShellCache":
            return .offlineClearShellCache
        case "openExternal":
            guard let rawURL = args["url"]?.stringValue,
                  let url = NormalizedServerURL.validateExternalURL(rawURL) else {
                throw BridgeError.invalidURL
            }
            return .openExternal(url: url)
        case "openInstanceSwitcher":
            return .openInstanceSwitcher
        default:
            throw BridgeError.unknownOp(envelope.op)
        }
    }

    private static func optionalString(_ args: [String: JSONValue], key: String, maxChars: Int) throws -> String? {
        guard let raw = args[key], !raw.isNull else { return nil }
        guard let str = raw.stringValue else {
            throw BridgeError.invalidArguments("\(key) must be a string")
        }
        guard str.count <= maxChars else {
            throw BridgeError.invalidArguments("\(key) exceeds \(maxChars) characters")
        }
        return str
    }
}

/// Stateful per-`InstanceView` gate combining frame, envelope, rate-limit, online, and gesture checks.
public struct ImpHostGate: Sendable {
    public let pairedServer: NormalizedServerURL
    public var callBucket: TokenBucket
    public var hapticsBucket: TokenBucket
    public var activationGate: UserActivationGate

    public init(pairedServer: NormalizedServerURL) {
        self.pairedServer = pairedServer
        self.callBucket = TokenBucket(
            ratePerSecond: ImpromptuConstants.bridgeRatePerSecond,
            burst: ImpromptuConstants.bridgeRateBurst
        )
        self.hapticsBucket = TokenBucket(
            ratePerSecond: ImpromptuConstants.hapticsRatePerSecond,
            burst: ImpromptuConstants.hapticsRateBurst
        )
        self.activationGate = UserActivationGate()
    }

    public mutating func recordUserActivation(at now: TimeInterval) {
        activationGate.recordActivation(at: now)
    }

    public mutating func authorize(
        frame: FrameContext,
        body: Any,
        now: TimeInterval,
        isOnline: Bool
    ) throws -> ImpHostRequest {
        try FrameGuard.verifyZoneB(frame, pairedServer: pairedServer)
        guard callBucket.consume(now: now) else {
            throw BridgeError.rateLimited
        }
        let envelope = try BridgeEnvelope.parse(body: body, rejectTier1Keys: true)
        let request = try ImpHostRequest.decode(envelope)
        if case .hapticsTrigger = request, !hapticsBucket.consume(now: now) {
            throw BridgeError.rateLimited
        }
        if request.requiresOnline && !isOnline {
            throw BridgeError.onlineRequired
        }
        if request.requiresUserActivation && !activationGate.consume(at: now) {
            throw BridgeError.userActivationRequired
        }
        return request
    }
}

/// Generates the frozen `window.ImpHost` (`imp-host-v1`) and offline cold-boot
/// subresource-error `WKUserScript` sources (`.atDocumentStart`, `forMainFrameOnly: true`).
public enum ImpHostScripts {
    public static func makeBootstrapScript(
        pairedServer: NormalizedServerURL,
        eventChannel: String,
        eventToken: String,
        initialInsets: SafeInsets,
        enableOfflineBootGuard: Bool,
        bootGeneration: UInt64? = nil,
        capabilities: [String] = ImpromptuConstants.impHostCapabilities
    ) -> String {
        let originJSON = jsonLiteral(.string(pairedServer.origin.serialized))
        let basePathJSON = jsonLiteral(.string(pairedServer.basePath))
        let channelJSON = jsonLiteral(.string(eventChannel))
        let tokenJSON = jsonLiteral(.string(eventToken))
        let capsJSON = jsonLiteral(.array(capabilities.map(JSONValue.string)))
        let insetsJSON = jsonLiteral(initialInsets.toJSONValue())
        let guardFlag = enableOfflineBootGuard ? "true" : "false"
        let bootGenJSON = bootGeneration.flatMap {
            $0 > 0 && $0 <= UInt64(ImpromptuConstants.maxSafeJSInteger) ? String($0) : nil
        } ?? "null"

        return """
        (() => {
          'use strict';
          if (window.top !== window) return;
          const PAIRED_ORIGIN = \(originJSON);
          const BASE_PATH = \(basePathJSON);
          const EVENT_CHANNEL = \(channelJSON);
          const EVENT_TOKEN = \(tokenJSON);
          const OFFLINE_GUARD = \(guardFlag);
          const BOOT_GENERATION = \(bootGenJSON);
          const loc = window.location;
          if (!loc || loc.origin !== PAIRED_ORIGIN) return;
          const rawPath = typeof loc.pathname === 'string' && loc.pathname.length > 0 ? loc.pathname : '/';
          if (rawPath.indexOf('\\\\') !== -1 || /%2[ef]|%5c/i.test(rawPath)) return;
          const segs = rawPath.split('/');
          for (let i = 0; i < segs.length; i += 1) {
            if (segs[i] === '.' || segs[i] === '..') return;
          }
          let relPath = rawPath;
          if (BASE_PATH.length > 0) {
            if (rawPath === BASE_PATH) relPath = '/';
            else if (rawPath.startsWith(BASE_PATH + '/')) relPath = rawPath.slice(BASE_PATH.length);
            else return;
          }
          const lowerRel = relPath.toLowerCase();
          if (
            lowerRel === '/widget_frame' ||
            lowerRel.startsWith('/widget_frame/') ||
            lowerRel === '/api/frame' ||
            lowerRel.startsWith('/api/frame/')
          ) {
            return;
          }
          const wk = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.impHost;
          if (!wk || typeof wk.postMessage !== 'function') return;
          const postRaw = wk.postMessage.bind(wk);
          const freeze = Object.freeze;
          const defineProp = Object.defineProperty;
          const addListener = EventTarget.prototype.addEventListener;
          const removeListener = EventTarget.prototype.removeEventListener;
          const detailDesc = typeof CustomEvent === 'function'
            ? Object.getOwnPropertyDescriptor(CustomEvent.prototype, 'detail')
            : null;
          const getDetail = detailDesc && typeof detailDesc.get === 'function'
            ? (ev) => detailDesc.get.call(ev)
            : (ev) => ev && ev.detail;

          const FORBIDDEN = new Set(['__proto__', 'constructor', 'prototype']);
          const MAX_BYTES = 65536;
          const MAX_DEPTH = 16;
          const encoder = typeof TextEncoder === 'function' ? new TextEncoder() : null;
          const byteLen = (s) => (encoder ? encoder.encode(s).byteLength : unescape(encodeURIComponent(s)).length);

          function sanitize(val, depth, seen) {
            if (depth > MAX_DEPTH) throw new Error('ImpHost envelope exceeds max depth');
            if (val === null || typeof val === 'boolean' || typeof val === 'string') return val;
            if (typeof val === 'number') {
              if (!Number.isFinite(val)) throw new Error('ImpHost envelope contains non-finite number');
              return val;
            }
            if (typeof val !== 'object') throw new Error('ImpHost envelope requires plain JSON');
            if (seen.has(val)) throw new Error('ImpHost envelope contains cycle');
            seen.add(val);
            try {
              if (Array.isArray(val)) {
                const out = [];
                for (let i = 0; i < val.length; i += 1) out.push(sanitize(val[i], depth + 1, seen));
                return out;
              }
              const proto = Object.getPrototypeOf(val);
              if (proto !== Object.prototype && proto !== null) {
                throw new Error('ImpHost envelope requires plain object');
              }
              const out = {};
              const keys = Object.getOwnPropertyNames(val);
              for (let i = 0; i < keys.length; i += 1) {
                const k = keys[i];
                if (FORBIDDEN.has(k)) throw new Error('ImpHost envelope rejected forbidden key');
                const v = val[k];
                if (v !== undefined) out[k] = sanitize(v, depth + 1, seen);
              }
              return out;
            } finally {
              seen.delete(val);
            }
          }

          let nextId = 1;
          function call(op, rawArgs) {
            let envelope;
            try {
              const args = rawArgs === undefined ? {} : sanitize(rawArgs, 1, new Set());
              if (!args || typeof args !== 'object' || Array.isArray(args)) {
                throw new Error('ImpHost args must be a plain object');
              }
              envelope = { v: 1, id: String(nextId++), op, args };
              const encoded = JSON.stringify(envelope);
              if (byteLen(encoded) > MAX_BYTES) {
                throw new Error('ImpHost envelope exceeds 64 KiB');
              }
            } catch (err) {
              return Promise.reject(err);
            }
            return Promise.resolve().then(() => postRaw(envelope)).catch((err) => {
              const raw = err && typeof err.message === 'string' ? err.message : String(err || 'Bridge error');
              if (raw.startsWith('{') && raw.endsWith('}')) {
                try {
                  const parsed = JSON.parse(raw);
                  if (parsed && typeof parsed === 'object' && typeof parsed.message === 'string') {
                    const e = new Error(parsed.message);
                    if (typeof parsed.code === 'string') e.code = parsed.code;
                    throw e;
                  }
                } catch (inner) {
                  if (inner && inner.code) throw inner;
                }
              }
              throw err instanceof Error ? err : new Error(raw);
            });
          }

          const capSet = new Set(\(capsJSON));
          const capabilities = freeze({
            get size() { return capSet.size; },
            has: (value) => capSet.has(value),
            values: () => capSet.values(),
            keys: () => capSet.keys(),
            entries: () => capSet.entries(),
            forEach: (cb, thisArg) => {
              if (typeof cb !== 'function') return;
              capSet.forEach((v) => cb.call(thisArg, v, v, capabilities));
            },
            [Symbol.iterator]: () => capSet.values(),
          });

          const listeners = {
            resume: new Set(),
            pause: new Set(),
            network: new Set(),
            deepLink: new Set(),
            memoryWarning: new Set(),
            insets: new Set(),
            share: new Set(),
          };
          const pendingDeepLinks = [];

          function subscribe(bucket, fn, replay) {
            if (typeof fn !== 'function') return () => {};
            bucket.add(fn);
            if (replay && pendingDeepLinks.length > 0) {
              const batch = pendingDeepLinks.splice(0, pendingDeepLinks.length);
              for (let i = 0; i < batch.length; i += 1) {
                try { fn(batch[i]); } catch (_) {}
              }
            }
            return () => { bucket.delete(fn); };
          }

          function emit(bucket, payload, hasArg) {
            const snapshot = Array.from(bucket);
            for (let i = 0; i < snapshot.length; i += 1) {
              try {
                if (hasArg) snapshot[i](payload);
                else snapshot[i]();
              } catch (_) {}
            }
          }

          function normalizeInsets(raw) {
            const n = (v) => (typeof v === 'number' && Number.isFinite(v) && v > 0 ? v : 0);
            return freeze({
              top: n(raw && raw.top),
              right: n(raw && raw.right),
              bottom: n(raw && raw.bottom),
              left: n(raw && raw.left),
              keyboard: n(raw && raw.keyboard),
            });
          }

          let currentInsets = normalizeInsets(\(insetsJSON));
          function applyInsetVars(ins) {
            const root = document && document.documentElement;
            if (!root || !root.style || typeof root.style.setProperty !== 'function') return;
            root.style.setProperty('--imp-inset-top', ins.top + 'px');
            root.style.setProperty('--imp-inset-right', ins.right + 'px');
            root.style.setProperty('--imp-inset-bottom', ins.bottom + 'px');
            root.style.setProperty('--imp-inset-left', ins.left + 'px');
            root.style.setProperty('--imp-inset-kb', ins.keyboard + 'px');
          }
          applyInsetVars(currentInsets);
          if (document) {
            addListener.call(document, 'DOMContentLoaded', () => applyInsetVars(currentInsets), { once: true });
          }

          function callShellState(state) {
            if (BOOT_GENERATION === null) return call('offline.reportShellState', state || {});
            let args;
            try {
              args = sanitize(state || {}, 1, new Set());
              if (!args || typeof args !== 'object' || Array.isArray(args)) {
                throw new Error('ImpHost args must be a plain object');
              }
              args.bootGeneration = BOOT_GENERATION;
            } catch (err) {
              return Promise.reject(err);
            }
            return call('offline.reportShellState', args);
          }

          let offlineGuardArmed = OFFLINE_GUARD;
          let disarmOfflineGuard = () => {};
          if (OFFLINE_GUARD) {
            const reportFailure = (reason) => {
              if (!offlineGuardArmed) return;
              disarmOfflineGuard();
              callShellState({ status: 'failed', reason }).catch(() => {});
            };
            const onCaptureError = (ev) => {
              if (!offlineGuardArmed || !ev) return;
              const target = ev.target;
              if (target && target !== window && typeof target.tagName === 'string') {
                const tag = target.tagName.toUpperCase();
                if (tag === 'SCRIPT') {
                  reportFailure('missing_asset');
                  return;
                }
                if (tag === 'LINK') {
                  const rel = typeof target.rel === 'string' ? target.rel.toLowerCase() : '';
                  const isSheet = (target.relList && typeof target.relList.contains === 'function' && target.relList.contains('stylesheet'))
                    || rel.split(/\\s+/).indexOf('stylesheet') !== -1;
                  if (isSheet) reportFailure('missing_asset');
                  return;
                }
                return;
              }
              if (target === window || !target) {
                reportFailure('boot_error');
              }
            };
            const onRejection = () => {
              reportFailure('boot_error');
            };
            disarmOfflineGuard = () => {
              if (!offlineGuardArmed) return;
              offlineGuardArmed = false;
              removeListener.call(window, 'error', onCaptureError, true);
              removeListener.call(window, 'unhandledrejection', onRejection, false);
            };
            addListener.call(window, 'error', onCaptureError, true);
            addListener.call(window, 'unhandledrejection', onRejection, false);
          }

          addListener.call(window, EVENT_CHANNEL, (ev) => {
            if (ev && typeof ev.stopImmediatePropagation === 'function') {
              ev.stopImmediatePropagation();
            }
            let detail;
            try { detail = getDetail(ev); } catch (_) { return; }
            if (!detail || typeof detail !== 'object' || detail.token !== EVENT_TOKEN) return;
            const kind = detail.kind;
            const payload = detail.payload;
            if (kind === 'resume') {
              const hiddenMs = payload && typeof payload.hiddenMs === 'number' && Number.isFinite(payload.hiddenMs)
                ? Math.max(0, payload.hiddenMs) : 0;
              emit(listeners.resume, freeze({ hiddenMs }), true);
            } else if (kind === 'pause') {
              emit(listeners.pause, undefined, false);
            } else if (kind === 'network') {
              emit(listeners.network, Boolean(payload && payload.online), true);
            } else if (kind === 'deepLink' && payload && typeof payload.view === 'string') {
              const route = { view: payload.view };
              if (typeof payload.channel === 'string') route.channel = payload.channel;
              if (typeof payload.thread === 'string') route.thread = payload.thread;
              const frozen = freeze(route);
              if (listeners.deepLink.size === 0) {
                if (pendingDeepLinks.length >= 8) pendingDeepLinks.shift();
                pendingDeepLinks.push(frozen);
              } else {
                emit(listeners.deepLink, frozen, true);
              }
            } else if (kind === 'insets') {
              currentInsets = normalizeInsets(payload);
              applyInsetVars(currentInsets);
              emit(listeners.insets, currentInsets, true);
            } else if (kind === 'share' && payload && typeof payload === 'object') {
              emit(listeners.share, freeze(Object.assign({}, payload)), true);
            } else if (kind === 'memoryWarning') {
              emit(listeners.memoryWarning, undefined, false);
            } else if (kind === 'disarmOfflineGuard') {
              disarmOfflineGuard();
            }
          }, true);

          const host = freeze({
            kind: 'ios',
            protocol: 'imp-host-v1',
            version: 1,
            bridgeVersion: 1,
            capabilities,
            auth: freeze({
              getSessionState: () => call('auth.getSessionState', {}).then((r) => freeze({
                authenticated: Boolean(r && r.authenticated),
                expiresAtMs: r && typeof r.expiresAtMs === 'number' ? r.expiresAtMs : null,
                deviceId: r && typeof r.deviceId === 'string' ? r.deviceId : null,
              })),
              refreshSession: () => call('auth.refreshSession', {}).then((r) => Boolean(r && r.refreshed)),
              signOut: () => call('auth.signOut', {}).then(() => undefined),
            }),
            push: freeze({
              getStatus: () => call('push.getStatus', {}).then((r) => (r && typeof r.status === 'string' ? r.status : 'unsupported')),
              enable: (mode) => call('push.enable', { mode }).then((r) => Boolean(r && r.enabled)),
              disable: () => call('push.disable', {}).then(() => undefined),
            }),
            share: freeze({
              out: (item) => call('share.out', item || {}).then((r) => Boolean(r && r.shared)),
              onIncoming: (fn) => subscribe(listeners.share, fn, false),
            }),
            haptics: freeze({
              trigger: (kind) => { call('haptics.trigger', { kind }).catch(() => {}); },
            }),
            lifecycle: freeze({
              onResume: (fn) => subscribe(listeners.resume, fn, false),
              onPause: (fn) => subscribe(listeners.pause, fn, false),
              onNetworkChange: (fn) => subscribe(listeners.network, fn, false),
              onDeepLink: (fn) => subscribe(listeners.deepLink, fn, true),
              onMemoryWarning: (fn) => subscribe(listeners.memoryWarning, fn, false),
            }),
            insets: freeze({
              get: () => currentInsets,
              onChange: (fn) => subscribe(listeners.insets, fn, false),
            }),
            offline: freeze({
              getWarmPolicy: () => call('offline.getWarmPolicy', {}).then((r) => freeze({
                warmedUiVersion: r && typeof r.warmedUiVersion === 'string' ? r.warmedUiVersion : null,
                warmedSchemaVersion: r && typeof r.warmedSchemaVersion === 'number' ? r.warmedSchemaVersion : null,
                warmedAtMs: r && typeof r.warmedAtMs === 'number' ? r.warmedAtMs : null,
                needsRewarm: Boolean(r && r.needsRewarm),
                isExpensive: Boolean(r && r.isExpensive),
                isConstrained: Boolean(r && r.isConstrained),
                lowStorage: Boolean(r && r.lowStorage),
              })),
              reportWarm: (info) => call('offline.reportWarm', info || {}).then(() => undefined),
              reportShellState: (state) => {
                if (state && (state.status === 'ready' || state.status === 'failed')) {
                  disarmOfflineGuard();
                }
                return callShellState(state).then(() => undefined);
              },
              reportQueuedCount: (count) => {
                if (typeof count !== 'number' || !Number.isFinite(count)) return;
                const clamped = Math.min(10000, Math.max(0, Math.trunc(count)));
                call('offline.reportQueuedCount', { count: clamped }).catch(() => {});
              },
              clearShellCache: () => call('offline.clearShellCache', {}).then(() => undefined),
            }),
            openExternal: (url) => call('openExternal', { url }).then((r) => Boolean(r && r.opened)),
            openInstanceSwitcher: () => { call('openInstanceSwitcher', {}).catch(() => {}); },
          });

          defineProp(window, 'ImpHost', {
            value: host,
            writable: false,
            configurable: false,
            enumerable: true,
          });
        })();
        """
    }

    private static func jsonLiteral(_ value: JSONValue) -> String {
        (try? value.encodeString()) ?? "null"
    }
}
