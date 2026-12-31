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
        WebOrigin.from(url: url) == zoneAOrigin
    }

    public static var zoneAOrigin: WebOrigin {
        WebOrigin(
            scheme: ImpromptuConstants.zoneAScheme,
            host: ImpromptuConstants.zoneAHost,
            port: nil
        )
    }
}

/// Pure, fail-closed policy governing `WKDownloadDelegate` downloads across Zone A and Zone B.
/// Permits only main-frame-initiated same-origin `blob:` and in-scope `<a download>` URLs,
/// rejecting sandboxed subframes, `blob:null/`, `data:`, cross-origin URLs, and path traversal.
public enum WebDownloadPolicy {
    public static let maxExpectedBytes: Int64 = 256 * 1024 * 1024
    public static let maxFilenameUTF8Bytes = 180
    public static let fallbackFilename = "download"

    /// Extracts the embedded tuple origin of a `blob:<scheme>://<host>[:<port>]/<id>` URL.
    /// Rejects opaque `blob:null/...`, embedded credentials, whitespace, and empty paths.
    public static func blobOrigin(of url: URL) -> WebOrigin? {
        guard url.scheme?.lowercased() == "blob" else { return nil }
        let raw = url.absoluteString
        guard raw.count > 5 else { return nil }
        let inner = String(raw.dropFirst(5))
        guard !inner.isEmpty,
              !inner.contains("\\"),
              !inner.lowercased().hasPrefix("null/"),
              let schemeRange = inner.range(of: "://") else {
            return nil
        }
        let afterScheme = inner[schemeRange.upperBound...]
        let authEnd = afterScheme.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? afterScheme.endIndex
        guard !afterScheme[..<authEnd].contains("@"),
              let components = URLComponents(string: inner),
              components.user == nil,
              components.password == nil,
              components.path.count > 1,
              components.path.hasPrefix("/"),
              let innerURL = components.url else {
            return nil
        }
        return WebOrigin.from(url: innerURL)
    }

    /// Allows Zone A downloads strictly from the verified Zone A main frame targeting
    /// `capacitor://localhost` or `blob:capacitor://localhost/<id>`.
    public static func allowsZoneADownload(url: URL, sourceFrame: FrameContext) -> Bool {
        guard (try? FrameGuard.verifyZoneA(sourceFrame)) != nil else { return false }
        return allowsZoneADownloadURL(url)
    }

    /// Validates a Zone A download URL (used for main-frame responses without a source frame).
    public static func allowsZoneADownloadURL(_ url: URL) -> Bool {
        if let origin = blobOrigin(of: url) {
            return origin == FrameGuard.zoneAOrigin
        }
        return FrameGuard.allowsZoneAMainFrameNavigation(to: url)
    }

    /// Allows Zone B downloads strictly from the verified paired main frame targeting
    /// `(pairedOrigin, base_path)` or `blob:<pairedOrigin>/<id>`.
    public static func allowsZoneBDownload(
        url: URL,
        sourceFrame: FrameContext,
        pairedServer: NormalizedServerURL
    ) -> Bool {
        guard (try? FrameGuard.verifyZoneB(sourceFrame, pairedServer: pairedServer)) != nil else {
            return false
        }
        return allowsZoneBDownloadURL(url, pairedServer: pairedServer)
    }

    /// Validates a Zone B download URL (used for main-frame responses without a source frame).
    public static func allowsZoneBDownloadURL(_ url: URL, pairedServer: NormalizedServerURL) -> Bool {
        if let origin = blobOrigin(of: url) {
            return origin == pairedServer.origin
        }
        return FrameGuard.allowsZoneBMainFrameNavigation(to: url, pairedServer: pairedServer)
    }

    /// Allows HTTP redirects during a Zone A download only within `capacitor://localhost`.
    public static func allowsZoneARedirect(to url: URL) -> Bool {
        FrameGuard.allowsZoneAMainFrameNavigation(to: url)
    }

    /// Allows HTTP redirects during a Zone B download only within `(pairedOrigin, base_path)`.
    public static func allowsZoneBRedirect(to url: URL, pairedServer: NormalizedServerURL) -> Bool {
        FrameGuard.allowsZoneBMainFrameNavigation(to: url, pairedServer: pairedServer)
    }

    /// Rejects responses advertising a payload larger than `maxExpectedBytes` (allowing `-1` unknown).
    public static func allowsExpectedContentLength(_ expectedBytes: Int64) -> Bool {
        expectedBytes <= 0 || expectedBytes <= maxExpectedBytes
    }

    /// Sanitizes an untrusted `suggestedFilename` into a single safe basename inside a temp dir.
    public static func sanitizeFilename(_ suggested: String) -> String {
        let unified = suggested.replacingOccurrences(of: "\\", with: "/")
        let lastSegment = unified.split(separator: "/", omittingEmptySubsequences: false).last.map(String.init) ?? ""
        var cleanedScalars = String.UnicodeScalarView()
        cleanedScalars.reserveCapacity(lastSegment.unicodeScalars.count)
        for scalar in lastSegment.unicodeScalars {
            if scalar.value <= 0x1F || scalar.value == 0x7F {
                continue
            }
            if scalar == ":" {
                cleanedScalars.append("_")
            } else {
                cleanedScalars.append(scalar)
            }
        }
        var name = String(cleanedScalars).trimmingCharacters(in: .whitespacesAndNewlines)
        while let first = name.first, first == "." || first.isWhitespace || first.isNewline {
            name.removeFirst()
        }
        name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name != ".", name != ".." else {
            return fallbackFilename
        }
        if name.utf8.count <= maxFilenameUTF8Bytes {
            return name
        }
        var stem = name
        var ext = ""
        if let dotIdx = name.lastIndex(of: "."), dotIdx > name.startIndex {
            let candidateExt = String(name[dotIdx...])
            if candidateExt.utf8.count <= 16,
               candidateExt.unicodeScalars.allSatisfy({ $0.isASCII }) {
                stem = String(name[..<dotIdx])
                ext = candidateExt
            }
        }
        let budget = max(1, maxFilenameUTF8Bytes - ext.utf8.count)
        var truncated = ""
        var used = 0
        for ch in stem {
            let len = ch.utf8.count
            if used + len > budget { break }
            truncated.append(ch)
            used += len
        }
        if truncated.isEmpty {
            return fallbackFilename + ext
        }
        return truncated + ext
    }
}

/// Pure user-activation check for outbound external links triggered from `WKWebView`.
/// WebKit already gates `createWebViewWith` (`window.open`) on transient activation because
/// `javaScriptCanOpenWindowsAutomatically = false`, so VoiceOver may open both `.linkActivated`
/// links and new-window actions without having delivered a raw `UITouch` to the recognizer.
public enum ExternalLinkActivationPolicy {
    public static func isAllowed(
        consumedGesture: Bool,
        isVoiceOverRunning: Bool,
        isLinkActivated: Bool,
        isNewWindow: Bool
    ) -> Bool {
        consumedGesture || (isVoiceOverRunning && (isLinkActivated || isNewWindow))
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

/// Native-side recent user activation gate for `openExternal` and `clearShellCache`.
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
    case instanceSetPushMode(pairingId: String, mode: PushMode?)
    case instanceWipeSpacePartition(pairingId: String, storeId: String)
    case authOpenSSO(baseURL: NormalizedServerURL, pairingId: String?, oidc: Bool)
    case systemOpenExternal(url: URL)
    case systemReportIssue(pairingId: String?, baseURL: String?, summary: String)
    case biometricUnlock(reason: String)
    case uiBundleStatus
    case uiBundleCheck(manifestURL: String?)
    case uiBundleApply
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

        case "uiBundle.apply":
            return .uiBundleApply

        case "uiBundle.setPinned":
            guard let pinned = args["pinned"]?.boolValue else {
                throw BridgeError.invalidArguments("uiBundle.setPinned requires boolean pinned")
            }
            return .uiBundleSetPinned(pinned: pinned)

        case "instance.setPushMode":
            guard let rawId = args["pairingId"]?.stringValue,
                  let parsed = Identifiers.parsePairingId(rawId) else {
                throw BridgeError.invalidArguments("instance.setPushMode requires a UUIDv4 pairingId")
            }
            guard let rawMode = args["mode"]?.stringValue else {
                throw BridgeError.invalidArguments("instance.setPushMode requires mode")
            }
            if rawMode == "off" {
                return .instanceSetPushMode(pairingId: parsed.canonical, mode: nil)
            }
            guard let mode = PushMode(rawValue: rawMode) else {
                throw BridgeError.invalidArguments("instance.setPushMode mode must be 'e2ee', 'wake', or 'off'")
            }
            return .instanceSetPushMode(pairingId: parsed.canonical, mode: mode)

        case "instance.wipeSpacePartition":
            guard let rawId = args["pairingId"]?.stringValue,
                  let parsed = Identifiers.parsePairingId(rawId) else {
                throw BridgeError.invalidArguments("instance.wipeSpacePartition requires a UUIDv4 pairingId")
            }
            guard let storeId = args["storeId"]?.stringValue,
                  Identifiers.isValidSpaceId(storeId),
                  storeId != "default",
                  storeId != "personal" else {
                throw BridgeError.invalidArguments("instance.wipeSpacePartition storeId must be a valid shared space ID")
            }
            return .instanceWipeSpacePartition(pairingId: parsed.canonical, storeId: storeId)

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
    case pairingDeepLink(pairingId: String, instanceId: String, route: InstanceRoute)
    case uiBundleUpdated(status: UIBundleStatus)
    case hostConstraints(HostConstraints)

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
        case let .pairingDeepLink(pairingId, instanceId, route):
            return .object([
                "type": .string("deep_link"),
                "pairingId": .string(pairingId.lowercased()),
                "instanceId": .string(instanceId),
                "route": route.toJSONValue(),
            ])
        case let .uiBundleUpdated(status):
            return .object([
                "type": .string("ui_bundle_updated"),
                "status": status.toJSONValue(),
            ])
        case let .hostConstraints(constraints):
            return .object([
                "type": .string("host_constraints"),
                "lowData": .bool(constraints.lowData),
                "lowPower": .bool(constraints.lowPower),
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

/// Foreground status-bar icon/text style requested by the active page theme (`status_bar.v1`).
public enum StatusBarStyle: String, Equatable, Sendable {
    /// Light status-bar icons/text for dark page surfaces.
    case lightContent = "light-content"
    /// Dark status-bar icons/text for light page surfaces.
    case darkContent = "dark-content"
    /// Follow the host/system interface style.
    case auto = "auto"
}

/// Validated opaque 8-bit sRGB color decoded from a strict `#rrggbb` hex string.
public struct StatusBarRGB: Equatable, Sendable {
    public let red: UInt8
    public let green: UInt8
    public let blue: UInt8

    public init(red: UInt8, green: UInt8, blue: UInt8) {
        self.red = red
        self.green = green
        self.blue = blue
    }
}

/// Pure appearance-scoping policy ensuring Zone A's `ThemePreference` never overrides the
/// `UIWindow` or locks Zone B's `system` theme away from the OS `prefers-color-scheme`.
public enum HostAppearancePolicy {
    /// Window, root controller, and Zone B container always follow the OS trait collection.
    public static let windowThemeOverride: ThemePreference = .system

    public static func resolvedStatusBarStyle(
        isZoneBVisible: Bool,
        zoneBAppearance: StatusBarAppearance?,
        zoneATheme: ThemePreference
    ) -> StatusBarStyle {
        if isZoneBVisible {
            return zoneBAppearance?.style ?? .auto
        }
        switch zoneATheme {
        case .dark: return .lightContent
        case .light: return .darkContent
        case .system: return .auto
        }
    }

    public static func resolvedBannerTheme(
        isZoneBVisible: Bool,
        zoneBAppearance: StatusBarAppearance?,
        zoneATheme: ThemePreference
    ) -> ThemePreference {
        if isZoneBVisible {
            switch zoneBAppearance?.style {
            case .lightContent: return .dark
            case .darkContent: return .light
            case .auto, .none: return .system
            }
        }
        return zoneATheme
    }
}

/// Validated `statusBar.setStyle` payload (`status_bar.v1`).
public struct StatusBarAppearance: Equatable, Sendable {
    public let style: StatusBarStyle
    /// Canonical lowercase `#rrggbb` surface color, or `nil` to keep the host launch surface.
    public let backgroundColor: String?
    public let rgb: StatusBarRGB?

    public init(style: StatusBarStyle, backgroundColor: String? = nil) throws {
        self.style = style
        if let raw = backgroundColor {
            guard let parsed = Self.parseHexRGB(raw) else {
                throw BridgeError.invalidArguments("statusBar.setStyle backgroundColor must be #rrggbb")
            }
            self.backgroundColor = raw.lowercased()
            self.rgb = parsed
        } else {
            self.backgroundColor = nil
            self.rgb = nil
        }
    }

    public static func parseHexRGB(_ raw: String) -> StatusBarRGB? {
        let bytes = Array(raw.utf8)
        guard bytes.count == 7, bytes[0] == 0x23 else { return nil }
        func nibble(_ b: UInt8) -> UInt8? {
            switch b {
            case 0x30...0x39: return b - 0x30
            case 0x41...0x46: return b - 0x41 + 10
            case 0x61...0x66: return b - 0x61 + 10
            default: return nil
            }
        }
        guard let r1 = nibble(bytes[1]), let r0 = nibble(bytes[2]),
              let g1 = nibble(bytes[3]), let g0 = nibble(bytes[4]),
              let b1 = nibble(bytes[5]), let b0 = nibble(bytes[6]) else {
            return nil
        }
        return StatusBarRGB(red: (r1 << 4) | r0, green: (g1 << 4) | g0, blue: (b1 << 4) | b0)
    }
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

    /// Computes bottom keyboard overlap in view coordinates for a docked keyboard.
    /// Returns `0` for empty (`CGRect.zero`), off-screen, non-finite, or undocked/floating frames.
    public static func dockedKeyboardOverlap(
        viewMinY: Double = 0,
        viewMaxY: Double,
        keyboardMinY: Double,
        keyboardMaxY: Double,
        keyboardWidth: Double,
        keyboardHeight: Double
    ) -> Double {
        guard viewMinY.isFinite,
              viewMaxY.isFinite,
              keyboardMinY.isFinite,
              keyboardMaxY.isFinite,
              keyboardWidth.isFinite,
              keyboardHeight.isFinite,
              viewMaxY > viewMinY,
              keyboardWidth > 0,
              keyboardHeight > 0,
              keyboardMinY < viewMaxY,
              keyboardMaxY >= viewMaxY - 1 else {
            return 0
        }
        return max(0, viewMaxY - max(viewMinY, keyboardMinY))
    }

    /// Returns `true` when a pinned-shell `WKWebView` outer scroll view is neither actively
    /// zooming nor settled at a pinch-zoom scale above `1.01`.
    public static func isOuterScrollUnzoomed(
        isZooming: Bool,
        isZoomBouncing: Bool,
        zoomScale: Double
    ) -> Bool {
        !isZooming
            && !isZoomBouncing
            && zoomScale.isFinite
            && zoomScale <= 1.01
    }

    /// Returns `true` when an unzoomed pinned-shell `WKWebView` outer scroll view drifted away
    /// from `(0, 0)` and should be snapped back, leaving active or settled pinch-zoom intact.
    public static func shouldPinOuterScrollOffset(
        isZooming: Bool,
        isZoomBouncing: Bool,
        zoomScale: Double,
        offsetX: Double,
        offsetY: Double
    ) -> Bool {
        isOuterScrollUnzoomed(
            isZooming: isZooming,
            isZoomBouncing: isZoomBouncing,
            zoomScale: zoomScale
        ) && (offsetX != 0 || offsetY != 0)
    }

    /// Resolves the next docked keyboard height and whether all pinned `WKWebView` surfaces
    /// (Zone A and Zone B) must re-sync insets and/or reset outer scroll offsets.
    /// `didChangeFrame` and `didHide` always re-sync all surfaces so post-animation layout
    /// shrink or silent `visualViewport` restoration cannot leave stale padding on `<imp-shell>`.
    public static func keyboardTransition(
        previousHeight: Double,
        event: KeyboardViewportEvent
    ) -> KeyboardViewportTransition {
        let prev = previousHeight.isFinite ? max(0, previousHeight) : 0
        switch event {
        case let .willChangeFrame(overlap):
            let next = overlap.isFinite ? max(0, overlap) : 0
            return KeyboardViewportTransition(
                keyboardHeight: next,
                shouldSyncAllInsets: next != prev,
                shouldResetScrollOffsets: true
            )
        case let .didChangeFrame(overlap):
            let next = overlap.isFinite ? max(0, overlap) : 0
            return KeyboardViewportTransition(
                keyboardHeight: next,
                shouldSyncAllInsets: true,
                shouldResetScrollOffsets: true
            )
        case .willHide:
            return KeyboardViewportTransition(
                keyboardHeight: 0,
                shouldSyncAllInsets: prev != 0,
                shouldResetScrollOffsets: true
            )
        case .didHide:
            return KeyboardViewportTransition(
                keyboardHeight: 0,
                shouldSyncAllInsets: true,
                shouldResetScrollOffsets: true
            )
        }
    }

    /// Clamps a docked keyboard overlap to `[0, hostHeight - 1]` when `hostHeight` is finite and
    /// positive (or `[0, .infinity)` before initial layout), returning `0` for non-finite values.
    public static func clampedKeyboardOverlap(_ overlap: Double, hostHeight: Double) -> Double {
        guard overlap.isFinite, overlap > 0 else { return 0 }
        guard hostHeight.isFinite, hostHeight > 0 else { return overlap }
        return min(overlap, max(0, hostHeight - 1))
    }

    /// Returns the `SafeInsets` reported to web content when the native host already shrinks
    /// the `WKWebView` layout viewport by `keyboard` (`obscuredContentInsets` on iOS 26+ or the
    /// bottom layout constraint on iOS 17.5–25). Reports `keyboard: 0` so neither
    /// `BridgeEnvelope` nor older/cached server shells double-shrink `<imp-shell>` before
    /// WebKit commits the resized viewport, and subtracts the covered portion of `bottom` so
    /// `--imp-inset-bottom` matches `env(safe-area-inset-bottom)`.
    public func forNativelyResizedViewport() -> SafeInsets {
        SafeInsets(
            top: top,
            right: right,
            bottom: max(0, bottom - keyboard),
            left: left,
            keyboard: 0
        )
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

    /// Serializes an internal `insets` event payload, attaching the authoritative native
    /// `WKWebView.bounds.height` when finite and positive so `BridgeEnvelope` can deduplicate
    /// `interactive-widget=resizes-content` shrink without poisoning its baseline on blur/reload.
    public func toEventJSONValue(hostHeight: Double?) -> JSONValue {
        guard let hostHeight, hostHeight.isFinite, hostHeight > 0 else {
            return toJSONValue()
        }
        return .object([
            "top": .double(top),
            "right": .double(right),
            "bottom": .double(bottom),
            "left": .double(left),
            "keyboard": .double(keyboard),
            "hostHeight": .double(hostHeight),
        ])
    }
}

/// Normalized UIKit keyboard notification driving pinned `WKWebView` viewport synchronization.
public enum KeyboardViewportEvent: Equatable, Sendable {
    case willChangeFrame(overlap: Double)
    case didChangeFrame(overlap: Double)
    case willHide
    case didHide
}

/// Deterministic outcome of applying a `KeyboardViewportEvent` to the host keyboard state.
public struct KeyboardViewportTransition: Equatable, Sendable {
    public let keyboardHeight: Double
    public let shouldSyncAllInsets: Bool
    public let shouldResetScrollOffsets: Bool

    public init(keyboardHeight: Double, shouldSyncAllInsets: Bool, shouldResetScrollOffsets: Bool) {
        self.keyboardHeight = keyboardHeight
        self.shouldSyncAllInsets = shouldSyncAllInsets
        self.shouldResetScrollOffsets = shouldResetScrollOffsets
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
    case hapticsTrigger(kind: HapticKind)
    case statusBarSetStyle(StatusBarAppearance)
    case liveActivity(LiveActivityBridgeRequest)
    case offlineGetWarmPolicy
    case offlineReportWarm(WarmReport)
    case offlineReportShellState(status: ShellStateStatus, uiVersion: String?, reason: ShellStateReason?, bootGeneration: UInt64? = nil)
    case offlineReportQueuedCount(count: Int)
    case offlineClearShellCache
    case backgroundSetBadge(count: Int)
    case backgroundClearBadge
    case backgroundDrainStagedDeltas
    case backgroundClearStagedDeltas(storeId: String? = nil)
    case backgroundHandoffOutbox(items: [BackgroundOutboxHandoff])
    case backgroundDrainOutboxReceipts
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
        case .openExternal, .offlineClearShellCache:
            return true
        default:
            return false
        }
    }

    public var requiresOnline: Bool {
        if case .offlineClearShellCache = self { return true }
        return false
    }

    public var maxReplyBytes: Int {
        if case .backgroundDrainStagedDeltas = self {
            return ImpromptuConstants.maxStagedDeltaReplyBytes
        }
        return ImpromptuConstants.maxEnvelopeBytes
    }

    public static func decode(
        _ envelope: BridgeEnvelope,
        capabilities: [String] = ImpromptuConstants.impHostCapabilities,
        isDemoContext: Bool = false
    ) throws -> ImpHostRequest {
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
        case "haptics.trigger":
            guard let raw = args["kind"]?.stringValue, let kind = HapticKind(rawValue: raw) else {
                throw BridgeError.invalidArguments("haptics.trigger kind is invalid")
            }
            return .hapticsTrigger(kind: kind)
        case "statusBar.setStyle":
            guard let raw = args["style"]?.stringValue, let style = StatusBarStyle(rawValue: raw) else {
                throw BridgeError.invalidArguments("statusBar.setStyle style is invalid")
            }
            let bg = try optionalString(args, key: "backgroundColor", maxChars: 7)
            return .statusBarSetStyle(try StatusBarAppearance(style: style, backgroundColor: bg))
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
        case "background.setBadge":
            guard Self.hasAnyBackgroundCapability(capabilities, isDemoContext: isDemoContext) else {
                throw BridgeError.unknownOp(envelope.op)
            }
            guard let rawCount = args["count"]?.finiteDoubleValue else {
                throw BridgeError.invalidArguments("background.setBadge count must be a finite number")
            }
            let clamped = Int(min(max(rawCount.rounded(.towardZero), 0), Double(ImpromptuConstants.maxBadgeCount)))
            return .backgroundSetBadge(count: clamped)
        case "background.clearBadge":
            guard Self.hasAnyBackgroundCapability(capabilities, isDemoContext: isDemoContext) else {
                throw BridgeError.unknownOp(envelope.op)
            }
            return .backgroundClearBadge
        case "background.drainStagedDeltas":
            guard !isDemoContext,
                  capabilities.contains("background.delta_v1") || capabilities.contains("background.v1") else {
                throw BridgeError.unknownOp(envelope.op)
            }
            return .backgroundDrainStagedDeltas
        case "background.clearStagedDeltas":
            guard !isDemoContext,
                  capabilities.contains("background.delta_v1") || capabilities.contains("background.v1") else {
                throw BridgeError.unknownOp(envelope.op)
            }
            let storeId = try optionalString(args, key: "storeId", maxChars: 64)
            if let storeId, !Identifiers.isValidSpaceId(storeId) {
                throw BridgeError.invalidArguments("background.clearStagedDeltas storeId is invalid")
            }
            return .backgroundClearStagedDeltas(storeId: storeId)
        case "background.handoffOutbox":
            guard !isDemoContext,
                  capabilities.contains("background.outbox_v1") || capabilities.contains("background.v1") else {
                throw BridgeError.unknownOp(envelope.op)
            }
            guard let rawItems = args["items"]?.arrayValue,
                  rawItems.count <= ImpromptuConstants.maxOutboxItems else {
                throw BridgeError.invalidArguments("background.handoffOutbox items must be an array of at most \(ImpromptuConstants.maxOutboxItems) entries")
            }
            let parsed = try rawItems.map { try BackgroundOutboxHandoff.fromBridgeJSON($0) }
            return .backgroundHandoffOutbox(items: parsed)
        case "background.drainOutboxReceipts":
            guard !isDemoContext,
                  capabilities.contains("background.outbox_v1") || capabilities.contains("background.v1") else {
                throw BridgeError.unknownOp(envelope.op)
            }
            return .backgroundDrainOutboxReceipts
        case "openExternal":
            guard let rawURL = args["url"]?.stringValue,
                  let url = NormalizedServerURL.validateExternalURL(rawURL) else {
                throw BridgeError.invalidURL
            }
            return .openExternal(url: url)
        case "openInstanceSwitcher":
            return .openInstanceSwitcher
        default:
            if LiveActivityBridgeRequest.handles(envelope) {
                let enabled = capabilities.contains(LiveActivityBridgeContract.capability)
                return .liveActivity(
                    try LiveActivityBridgeContract.decodeRequest(
                        envelope,
                        capabilityEnabled: enabled,
                        isDemoContext: isDemoContext
                    )
                )
            }
            throw BridgeError.unknownOp(envelope.op)
        }
    }

    static func hasAnyBackgroundCapability(_ capabilities: [String], isDemoContext: Bool) -> Bool {
        !isDemoContext && (
            capabilities.contains("background.v1")
                || capabilities.contains("background.delta_v1")
                || capabilities.contains("background.outbox_v1")
        )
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
    public var capabilities: [String]
    public let isDemoContext: Bool
    public var callBucket: TokenBucket
    public var hapticsBucket: TokenBucket
    public var activationGate: UserActivationGate

    public init(
        pairedServer: NormalizedServerURL,
        capabilities: [String] = ImpromptuConstants.impHostCapabilities,
        isDemoContext: Bool = false
    ) {
        self.pairedServer = pairedServer
        self.capabilities = capabilities
        self.isDemoContext = isDemoContext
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
        let request = try ImpHostRequest.decode(
            envelope,
            capabilities: capabilities,
            isDemoContext: isDemoContext
        )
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
    private static let liveActivityHostSlot = "/* __IMP_HOST_LIVE_ACTIVITY__ */"
    private static let backgroundHostSlot = "/* __IMP_HOST_BACKGROUND__ */"
    private static let initialConstraintsSlot = "/* __IMP_HOST_INITIAL_CONSTRAINTS__ */ null"

    public static func makeBootstrapScript(
        pairedServer: NormalizedServerURL,
        eventChannel: String,
        eventToken: String,
        initialInsets: SafeInsets,
        enableOfflineBootGuard: Bool,
        bootGeneration: UInt64? = nil,
        capabilities: [String] = ImpromptuConstants.impHostCapabilities,
        isDemoContext: Bool = false,
        initialConstraints: HostConstraints = .none
    ) -> String {
        var base = makeBaseBootstrapScript(
            pairedServer: pairedServer,
            eventChannel: eventChannel,
            eventToken: eventToken,
            initialInsets: initialInsets,
            enableOfflineBootGuard: enableOfflineBootGuard,
            bootGeneration: bootGeneration,
            capabilities: capabilities,
            isDemoContext: isDemoContext
        ).replacingOccurrences(
            of: initialConstraintsSlot,
            with: jsonLiteral(initialConstraints.toJSONValue())
        )
        if ImpHostRequest.hasAnyBackgroundCapability(capabilities, isDemoContext: isDemoContext) {
            base = base.replacingOccurrences(of: backgroundHostSlot, with: makeBackgroundPropertySnippet())
        }
        guard capabilities.contains(LiveActivityBridgeContract.capability) else {
            return base
        }
        let snippet = LiveActivityBridgeContract.makeHostPropertySnippet(
            isDemoContext: isDemoContext
        )
        let indented = snippet
            .split(separator: "\n", omittingEmptySubsequences: false)
            .enumerated()
            .map { idx, line in idx == 0 ? String(line) : "    " + line }
            .joined(separator: "\n")
        return base.replacingOccurrences(of: liveActivityHostSlot, with: indented)
    }

    private static func makeBackgroundPropertySnippet() -> String {
        """
        background: freeze({
              setBadge: (count) => {
                if (typeof count !== 'number' || !Number.isFinite(count)) return Promise.resolve(false);
                const clamped = Math.min(999999, Math.max(0, Math.trunc(count)));
                return call('background.setBadge', { count: clamped }).then((r) => Boolean(r && r.ok));
              },
              clearBadge: () => call('background.clearBadge', {}).then((r) => Boolean(r && r.ok)),
              drainStagedDeltas: () => {
                if (!capSet.has('background.delta_v1') && !capSet.has('background.v1')) return Promise.resolve(freeze([]));
                return call('background.drainStagedDeltas', {}).then((r) => (r && Array.isArray(r.deltas) ? freeze(r.deltas) : freeze([])));
              },
              onStagedDelta: (fn) => subscribe(listeners.stagedDelta, fn, false),
              handoffOutbox: (items) => {
                if (!capSet.has('background.outbox_v1') && !capSet.has('background.v1')) return Promise.resolve(false);
                if (!Array.isArray(items) || items.length === 0) return Promise.resolve(false);
                return call('background.handoffOutbox', { items: items.slice(0, 100) }).then((r) => Boolean(r && r.accepted));
              },
              drainOutboxReceipts: () => {
                if (!capSet.has('background.outbox_v1') && !capSet.has('background.v1')) return Promise.resolve(freeze([]));
                return call('background.drainOutboxReceipts', {}).then((r) => (r && Array.isArray(r.receipts) ? freeze(r.receipts) : freeze([])));
              },
              onOutboxReceipts: (fn) => subscribe(listeners.outboxReceipts, fn, false),
              clearStagedDeltas: (storeId) => {
                if (!capSet.has('background.delta_v1') && !capSet.has('background.v1')) return Promise.resolve();
                const args = storeId === undefined || storeId === null ? {} : { storeId };
                return call('background.clearStagedDeltas', args).then(() => undefined);
              },
            }),
        """
    }

    private static func makeBaseBootstrapScript(
        pairedServer: NormalizedServerURL,
        eventChannel: String,
        eventToken: String,
        initialInsets: SafeInsets,
        enableOfflineBootGuard: Bool,
        bootGeneration: UInt64?,
        capabilities: [String],
        isDemoContext: Bool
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
            lowerRel === '/imp-frame.html' ||
            lowerRel === '/frame' ||
            lowerRel.startsWith('/frame/') ||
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
          const msgDataDesc = typeof MessageEvent === 'function'
            ? Object.getOwnPropertyDescriptor(MessageEvent.prototype, 'data')
            : null;
          const getMsgData = msgDataDesc && typeof msgDataDesc.get === 'function'
            ? (ev) => msgDataDesc.get.call(ev)
            : (ev) => ev && ev.data;
          const parseJSON = JSON.parse;
          const stringifyJSON = JSON.stringify;
          const URLCtor = typeof URL === 'function' ? URL : null;
          const reflectConstruct = typeof Reflect === 'object' && Reflect && typeof Reflect.construct === 'function'
            ? Reflect.construct
            : null;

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
          let onLiveActivityCall = null;
          let onLiveActivityResume = null;
          let onShellStateReported = null;
          function call(op, rawArgs, isAutoSync) {
            let envelope;
            try {
              const args = rawArgs === undefined ? {} : sanitize(rawArgs, 1, new Set());
              if (!args || typeof args !== 'object' || Array.isArray(args)) {
                throw new Error('ImpHost args must be a plain object');
              }
              envelope = { v: 1, id: String(nextId++), op, args };
              const encoded = stringifyJSON(envelope);
              if (byteLen(encoded) > MAX_BYTES) {
                throw new Error('ImpHost envelope exceeds 64 KiB');
              }
            } catch (err) {
              return Promise.reject(err);
            }
            const p = Promise.resolve().then(() => postRaw(envelope)).catch((err) => {
              const raw = err && typeof err.message === 'string' ? err.message : String(err || 'Bridge error');
              if (raw.startsWith('{') && raw.endsWith('}')) {
                try {
                  const parsed = parseJSON(raw);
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
            if (!isAutoSync && typeof onLiveActivityCall === 'function' && (op === 'liveActivity.sync' || op === 'liveActivity.end')) {
              onLiveActivityCall(op, p);
            }
            if (op === 'offline.reportShellState' && typeof onShellStateReported === 'function') {
              onShellStateReported(rawArgs, p);
            }
            return p;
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
            constraints: new Set(),
            stagedDelta: new Set(),
            outboxReceipts: new Set(),
          };
          const pendingDeepLinks = [];
          const IS_DEMO_CONTEXT = \(isDemoContext ? "true" : "false");
          const SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
          function isValidSpaceId(value) {
            return typeof value === 'string' && value !== 'all' && SPACE_ID_RE.test(value);
          }
          let shellReportedReady = !capSet.has('offline.shell_warm_v1');
          let pendingNeedsYou = false;
          let pendingNeedsYouStore = null;

          function applyNeedsYouInboxRoute(store) {
            try {
              const hist = window.history;
              if (!hist || typeof hist.pushState !== 'function' || typeof URLSearchParams !== 'function') return;
              const next = new URLSearchParams();
              if (isValidSpaceId(store)) next.set('store', store);
              next.set('view', 'tasks');
              next.set('tab', 'global');
              next.set('filter', 'needs_you');
              const basePath = typeof loc.pathname === 'string' && loc.pathname.length > 0 ? loc.pathname : '/';
              const hash = typeof loc.hash === 'string' ? loc.hash : '';
              const curFull = basePath + (typeof loc.search === 'string' ? loc.search : '') + hash;
              const nextFull = basePath + '?' + next.toString() + hash;
              if (nextFull !== curFull) {
                hist.pushState(null, '', nextFull);
                if (typeof window.dispatchEvent === 'function') {
                  const popEv = typeof PopStateEvent === 'function'
                    ? new PopStateEvent('popstate')
                    : (typeof Event === 'function' ? new Event('popstate') : null);
                  if (popEv) window.dispatchEvent(popEv);
                }
              }
            } catch (_) {}
          }

          onShellStateReported = (rawArgs, p) => {
            const status = rawArgs && typeof rawArgs === 'object' ? rawArgs.status : null;
            if (status === 'failed') {
              pendingNeedsYou = false;
              pendingNeedsYouStore = null;
              return;
            }
            if (status !== 'ready') return;
            const settle = () => {
              shellReportedReady = true;
              if (!pendingNeedsYou) return;
              // Yield past the caller's `await reportReady()` -> `nativeBridge.markReady()` turn so any
              // earlier buffered route runs before a newer `needs_you`, while any later non-`needs_you`
              // deep link clears `pendingNeedsYou` first.
              const flush = () => {
                if (!pendingNeedsYou) return;
                const store = pendingNeedsYouStore;
                pendingNeedsYou = false;
                pendingNeedsYouStore = null;
                applyNeedsYouInboxRoute(store);
              };
              if (typeof setTimeout === 'function') setTimeout(flush, 0);
              else Promise.resolve().then(() => Promise.resolve().then(() => Promise.resolve().then(flush)));
            };
            p.then(settle, () => {});
          };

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
          let insetBaseW = 0;
          let insetBaseH = 0;
          let insetHostW = 0;
          let insetHostH = 0;
          let insetWasShrunk = false;
          let lastEmittedEffKb = -1;
          let dispatchingInsetResize = false;
          let insetSettleRaf = 0;
          function isEditableActive() {
            const ae = document && document.activeElement;
            if (!ae) return false;
            const tag = typeof ae.tagName === 'string' ? ae.tagName : '';
            return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'IFRAME' || Boolean(ae.isContentEditable);
          }
          function computeEffectiveKb(rawKb) {
            const root = document && document.documentElement;
            const vw = typeof window !== 'undefined' && typeof window.innerWidth === 'number' ? window.innerWidth : 0;
            const vh = typeof window !== 'undefined' && typeof window.innerHeight === 'number' && window.innerHeight > 0
              ? window.innerHeight
              : (root && typeof root.clientHeight === 'number' ? root.clientHeight : 0);
            const vv = typeof window !== 'undefined' ? window.visualViewport : null;
            const unzoomed = !vv || typeof vv.scale !== 'number' || Math.abs((vv.scale || 1) - 1) < 0.05;
            if (vw > 0 && vh > 0 && unzoomed) {
              if (insetHostH > 0 && insetHostW > 0 && Math.abs(vw - insetHostW) > 2) {
                insetHostH = 0;
                insetHostW = 0;
              }
              const widthChanged = Math.abs(vw - insetBaseW) > 2;
              if (widthChanged || vh > insetBaseH || (rawKb === 0 && !isEditableActive() && !insetWasShrunk)) {
                insetBaseW = vw;
                insetBaseH = vh;
                insetWasShrunk = false;
              } else if (insetWasShrunk && vh >= insetBaseH - 2) {
                insetWasShrunk = false;
              }
              const refH = insetHostH > 0 ? insetHostH : insetBaseH;
              if (rawKb > 0 && refH - vh > 2) {
                insetWasShrunk = true;
                return Math.max(0, Math.round(rawKb - (refH - vh)));
              }
              if (rawKb > 0) insetWasShrunk = false;
            }
            return rawKb;
          }
          function makeEffectiveInsets(ins, effKb) {
            if (effKb === ins.keyboard) return ins;
            return freeze({
              top: ins.top,
              right: ins.right,
              bottom: ins.bottom,
              left: ins.left,
              keyboard: effKb,
            });
          }
          function resetOuterScroll(includeVvPan) {
            if (typeof window === 'undefined' || typeof window.scrollTo !== 'function') return false;
            const vv = window.visualViewport;
            if (vv && typeof vv.scale === 'number' && vv.scale > 1.01) return false;
            const sx = typeof window.scrollX === 'number' ? window.scrollX : 0;
            const sy = typeof window.scrollY === 'number' ? window.scrollY : 0;
            const vvPan = Boolean(
              includeVvPan
              && vv
              && ((typeof vv.offsetTop === 'number' && vv.offsetTop > 0)
                || (typeof vv.offsetLeft === 'number' && vv.offsetLeft > 0))
            );
            if (sx !== 0 || sy !== 0 || vvPan) {
              window.scrollTo(0, 0);
              return true;
            }
            return false;
          }
          function dispatchInsetResize() {
            if (dispatchingInsetResize || typeof window === 'undefined' || typeof window.dispatchEvent !== 'function' || typeof Event !== 'function') return;
            dispatchingInsetResize = true;
            try {
              window.dispatchEvent(new Event('resize'));
            } finally {
              dispatchingInsetResize = false;
            }
          }
          function applyInsetVars(ins) {
            const effKb = computeEffectiveKb(ins.keyboard);
            const root = document && document.documentElement;
            if (!root) return effKb;
            if (typeof root.setAttribute === 'function') {
              // Keep raw keyboard/host-height metadata for older servers' ios_shell_warm.ts
              // deduplication, without stamping a host-layout attribute or overriding keyboard CSS
              // (canonical PWA <imp-shell> owns keyboard sizing via visualViewport + 100dvh).
              root.setAttribute('data-imp-host-kb', String(ins.keyboard));
              if (insetHostH > 0) {
                root.setAttribute('data-imp-host-height', String(insetHostH));
              } else if (typeof root.removeAttribute === 'function') {
                root.removeAttribute('data-imp-host-height');
              }
            }
            if (!root.style || typeof root.style.setProperty !== 'function') return effKb;
            root.style.setProperty('--imp-inset-top', ins.top + 'px');
            root.style.setProperty('--imp-inset-right', ins.right + 'px');
            root.style.setProperty('--imp-inset-bottom', ins.bottom + 'px');
            root.style.setProperty('--imp-inset-left', ins.left + 'px');
            return effKb;
          }
          const HEX6 = /^#[0-9a-fA-F]{6}$/;
          let lastStatusBarKey = '';
          function sendStatusBar(appearance) {
            if (!capSet.has('status_bar.v1') || !appearance || typeof appearance !== 'object') return;
            const style = appearance.style;
            if (style !== 'light-content' && style !== 'dark-content' && style !== 'auto') return;
            const rawBg = appearance.backgroundColor;
            let bg = null;
            if (rawBg !== undefined && rawBg !== null) {
              if (typeof rawBg !== 'string' || !HEX6.test(rawBg)) return;
              bg = rawBg.toLowerCase();
            }
            const key = style + '|' + (bg || '');
            if (key === lastStatusBarKey) return;
            lastStatusBarKey = key;
            call('statusBar.setStyle', bg ? { style, backgroundColor: bg } : { style }).catch(() => {
              if (lastStatusBarKey === key) lastStatusBarKey = '';
            });
          }
          function isDarkHex(hex) {
            const r = parseInt(hex.slice(1, 3), 16);
            const g = parseInt(hex.slice(3, 5), 16);
            const b = parseInt(hex.slice(5, 7), 16);
            return r * 299 + g * 587 + b * 114 < 128000;
          }
          function syncStatusBarFromDom() {
            if (!capSet.has('status_bar.v1') || !document) return;
            const root = document.documentElement;
            const sc = root && typeof root.getAttribute === 'function' ? root.getAttribute('data-scheme') : null;
            const meta = typeof document.querySelector === 'function' ? document.querySelector('meta[name="theme-color"]') : null;
            const rawHex = meta && typeof meta.getAttribute === 'function' ? meta.getAttribute('content') : null;
            let hex = typeof rawHex === 'string' && HEX6.test(rawHex) ? rawHex.toLowerCase() : null;
            if (sc !== 'dark' && sc !== 'light' && !hex) return;
            const style = sc === 'dark'
              ? 'light-content'
              : sc === 'light'
                ? 'dark-content'
                : (isDarkHex(hex) ? 'light-content' : 'dark-content');
            if (hex && (sc === 'dark' || sc === 'light') && isDarkHex(hex) !== (sc === 'dark')) {
              hex = null;
            }
            sendStatusBar(hex ? { style, backgroundColor: hex } : { style });
          }
          const PREFETCH_HINT_SYM = typeof Symbol === 'function' && typeof Symbol.for === 'function'
            ? Symbol.for('imp.prefetch.hint.v1')
            : null;
          const PREFETCH_SYM = typeof Symbol === 'function' && typeof Symbol.for === 'function'
            ? Symbol.for('imp.prefetch.v1')
            : null;
          function normalizeConstraints(raw) {
            return freeze({
              lowData: Boolean(raw && raw.lowData === true),
              lowPower: Boolean(raw && raw.lowPower === true),
            });
          }
          let currentConstraints = capSet.has('constraints.v1')
            ? normalizeConstraints(/* __IMP_HOST_INITIAL_CONSTRAINTS__ */ null)
            : normalizeConstraints(null);
          function setBoolAttr(root, name, on) {
            if (on) {
              if (typeof root.setAttribute === 'function' && (typeof root.getAttribute !== 'function' || root.getAttribute(name) !== 'true')) {
                root.setAttribute(name, 'true');
              }
            } else if (typeof root.removeAttribute === 'function' && (typeof root.hasAttribute !== 'function' || root.hasAttribute(name))) {
              root.removeAttribute(name);
            }
          }
          function applyConstraintState(c) {
            if (!capSet.has('constraints.v1')) return;
            const root = document && document.documentElement;
            if (root) {
              setBoolAttr(root, 'data-low-power', c.lowPower);
              setBoolAttr(root, 'data-low-data', c.lowData);
            }
            const g = typeof window !== 'undefined' && window ? window : globalThis;
            if (PREFETCH_HINT_SYM) {
              try { g[PREFETCH_HINT_SYM] = c; } catch (_) {}
            }
            if (PREFETCH_SYM) {
              try {
                const pf = g[PREFETCH_SYM];
                if (pf && typeof pf.setHostConstraintHint === 'function') {
                  pf.setHostConstraintHint(c);
                }
              } catch (_) {}
            }
          }
          applyInsetVars(currentInsets);
          applyConstraintState(currentConstraints);
          if (document) {
            let docObserved = false;
            let headObserved = false;
            let rootObserved = false;
            let themeObserver = null;
            const attachThemeObserver = () => {
              if (!themeObserver) return;
              const root = document.documentElement;
              if (!root && !docObserved) {
                docObserved = true;
                try { themeObserver.observe(document, { childList: true }); } catch (_) {}
              }
              if (root && !rootObserved) {
                rootObserved = true;
                applyInsetVars(currentInsets);
                applyConstraintState(currentConstraints);
                try {
                  themeObserver.observe(root, { attributes: true, attributeFilter: ['data-scheme', 'data-theme', 'data-contrast'], childList: true });
                } catch (_) {}
              }
              const head = document.head;
              if (head && !headObserved) {
                headObserved = true;
                try {
                  themeObserver.observe(head, { childList: true, subtree: true, attributes: true, attributeFilter: ['content'] });
                } catch (_) {}
              }
            };
            if (capSet.has('status_bar.v1')) {
              syncStatusBarFromDom();
              if (typeof MutationObserver === 'function') {
                themeObserver = new MutationObserver(() => {
                  attachThemeObserver();
                  syncStatusBarFromDom();
                });
                attachThemeObserver();
              }
              if (typeof window.matchMedia === 'function') {
                try {
                  const mq = window.matchMedia('(prefers-color-scheme: dark)');
                  if (mq && typeof mq.addEventListener === 'function') {
                    mq.addEventListener('change', syncStatusBarFromDom);
                  }
                } catch (_) {}
              }
            }
            addListener.call(document, 'DOMContentLoaded', () => {
              applyInsetVars(currentInsets);
              applyConstraintState(currentConstraints);
              attachThemeObserver();
              syncStatusBarFromDom();
            }, { once: true });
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

          function syncViewportInsets() {
            if (dispatchingInsetResize) return;
            if (currentInsets.keyboard > 0) {
              const effKb = applyInsetVars(currentInsets);
              if (effKb !== lastEmittedEffKb) {
                lastEmittedEffKb = effKb;
                emit(listeners.insets, makeEffectiveInsets(currentInsets, effKb), true);
              }
            } else {
              computeEffectiveKb(0);
            }
          }
          addListener.call(window, 'resize', syncViewportInsets, true);
          // iOS 27.3+ WebKit commits interactive-widget=resizes-content via visualViewport.resize
          // without always firing window.resize first; keep effective insets in sync on both.
          const initVv = window.visualViewport;
          if (initVv && typeof initVv.addEventListener === 'function') {
            if (typeof EventTarget === 'function' && initVv instanceof EventTarget) {
              addListener.call(initVv, 'resize', syncViewportInsets, { passive: true });
            } else {
              initVv.addEventListener('resize', syncViewportInsets, { passive: true });
            }
          }
          addListener.call(window, 'scroll', () => {
            if (resetOuterScroll(false)) dispatchInsetResize();
          }, { passive: true });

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
              if (typeof onLiveActivityResume === 'function') onLiveActivityResume();
              const hiddenMs = payload && typeof payload.hiddenMs === 'number' && Number.isFinite(payload.hiddenMs)
                ? Math.max(0, payload.hiddenMs) : 0;
              emit(listeners.resume, freeze({ hiddenMs }), true);
            } else if (kind === 'pause') {
              emit(listeners.pause, undefined, false);
            } else if (kind === 'network') {
              emit(listeners.network, Boolean(payload && payload.online), true);
            } else if (kind === 'deepLink' && payload && typeof payload.view === 'string') {
              let rawStore = null;
              if (payload.store !== undefined && payload.store !== null) {
                if (!isValidSpaceId(payload.store)) return;
                rawStore = payload.store;
              }
              const rawView = payload.view.trim();
              const rawChannel = typeof payload.channel === 'string' ? payload.channel.trim() : '';
              const rawThread = typeof payload.thread === 'string' ? payload.thread.trim() : '';
              if (rawView === 'needs_you' && rawThread.length === 0) {
                // `needs_you` is not a standalone Workbench page id (it maps to Tasks Global
                // `filter=needs_you`); never emit unowned `view: 'needs_you'` into `listeners.deepLink`
                // where pre-`markReady()` buffering would fall back to the default `chat` page.
                if (shellReportedReady) {
                  pendingNeedsYou = false;
                  pendingNeedsYouStore = null;
                  applyNeedsYouInboxRoute(rawStore);
                } else {
                  pendingNeedsYou = true;
                  pendingNeedsYouStore = rawStore;
                }
              } else {
                pendingNeedsYou = false;
                pendingNeedsYouStore = null;
                const route = rawView === 'needs_you' ? { view: 'chat' } : { view: rawView };
                if (rawStore !== null) {
                  route.store = rawStore;
                }
                if (rawChannel.length > 0 && !(rawView === 'needs_you' && rawChannel.toLowerCase() === 'main')) {
                  route.channel = rawView === 'needs_you' ? rawChannel : payload.channel;
                }
                if (rawThread.length > 0) {
                  route.thread = rawView === 'needs_you' ? rawThread : payload.thread;
                }
                const frozen = freeze(route);
                if (listeners.deepLink.size === 0) {
                  if (pendingDeepLinks.length >= 8) pendingDeepLinks.shift();
                  pendingDeepLinks.push(frozen);
                } else {
                  emit(listeners.deepLink, frozen, true);
                }
              }
            } else if (kind === 'insets') {
              const rawHostH = payload && typeof payload.hostHeight === 'number' && Number.isFinite(payload.hostHeight) && payload.hostHeight > 0
                ? payload.hostHeight
                : 0;
              insetHostH = rawHostH;
              insetHostW = rawHostH > 0 && typeof window !== 'undefined' && typeof window.innerWidth === 'number' ? window.innerWidth : 0;
              currentInsets = normalizeInsets(payload);
              const effKb = applyInsetVars(currentInsets);
              lastEmittedEffKb = effKb;
              resetOuterScroll(true);
              emit(listeners.insets, makeEffectiveInsets(currentInsets, effKb), true);
              dispatchInsetResize();
              if (insetSettleRaf && typeof window.cancelAnimationFrame === 'function') {
                window.cancelAnimationFrame(insetSettleRaf);
                insetSettleRaf = 0;
              }
              if (currentInsets.keyboard === 0 && typeof window.requestAnimationFrame === 'function') {
                const vv0 = window.visualViewport;
                const vvH0 = vv0 && typeof vv0.height === 'number' ? vv0.height : 0;
                const vvT0 = vv0 && typeof vv0.offsetTop === 'number' ? vv0.offsetTop : 0;
                insetSettleRaf = window.requestAnimationFrame(() => {
                  insetSettleRaf = 0;
                  if (currentInsets.keyboard !== 0) return;
                  const scrolled = resetOuterScroll(true);
                  const vv1 = window.visualViewport;
                  const vvH1 = vv1 && typeof vv1.height === 'number' ? vv1.height : 0;
                  const vvT1 = vv1 && typeof vv1.offsetTop === 'number' ? vv1.offsetTop : 0;
                  if (scrolled || vvH1 !== vvH0 || vvT1 !== vvT0) dispatchInsetResize();
                });
              }
            } else if (kind === 'constraints' && capSet.has('constraints.v1') && payload && typeof payload === 'object') {
              currentConstraints = normalizeConstraints(payload);
              applyConstraintState(currentConstraints);
              emit(listeners.constraints, currentConstraints, true);
            } else if (kind === 'stagedDelta' && !IS_DEMO_CONTEXT && (capSet.has('background.delta_v1') || capSet.has('background.v1')) && payload && typeof payload === 'object' && !Array.isArray(payload)) {
              emit(listeners.stagedDelta, freeze(Object.assign({}, payload)), true);
            } else if (kind === 'outboxReceipts' && !IS_DEMO_CONTEXT && (capSet.has('background.outbox_v1') || capSet.has('background.v1')) && Array.isArray(payload)) {
              emit(listeners.outboxReceipts, freeze(payload.slice()), true);
            } else if (kind === 'memoryWarning') {
              emit(listeners.memoryWarning, undefined, false);
            } else if (kind === 'disarmOfflineGuard') {
              disarmOfflineGuard();
            }
          }, true);

          if (!IS_DEMO_CONTEXT && capSet.has('live_activity.v1') && capSet.has('auth.session_v1') && typeof Proxy === 'function' && reflectConstruct) {
            let primaryStoreId = '';
            let lastLiveSummaryKey = '';
            let liveSummaryActive = false;
            let liveSummaryInFlight = false;
            let liveSyncGen = 0;
            let explicitLiveOverride = false;

            onLiveActivityResume = () => {
              lastLiveSummaryKey = '';
            };
            onLiveActivityCall = (op, p) => {
              liveSyncGen += 1;
              const gen = liveSyncGen;
              liveSummaryInFlight = false;
              if (op === 'liveActivity.sync') {
                // Yield passive SSE auto-sync to the explicit caller until `liveActivity.end` or `auth_required`.
                explicitLiveOverride = true;
                lastLiveSummaryKey = '';
                liveSummaryInFlight = true;
                p.then(
                  (res) => {
                    if (gen !== liveSyncGen) return;
                    liveSummaryInFlight = false;
                    liveSummaryActive = Boolean(res && res.active);
                  },
                  () => {
                    if (gen !== liveSyncGen) return;
                    liveSummaryInFlight = false;
                  },
                );
              } else if (op === 'liveActivity.end') {
                explicitLiveOverride = false;
                lastLiveSummaryKey = '';
                p.then(
                  () => {
                    if (gen !== liveSyncGen) return;
                    liveSummaryActive = false;
                  },
                  () => {},
                );
              }
            };

            const isPlainObj = (v) => Boolean(v && typeof v === 'object' && !Array.isArray(v));
            const asSafeCount = (v) => (
              typeof v === 'number' && Number.isSafeInteger(v) && v >= 0 ? v : null
            );
            const pickCount = (obj, primary, fallback) => {
              if (!isPlainObj(obj)) return null;
              const a = asSafeCount(obj[primary]);
              if (a !== null) return a;
              return fallback ? asSafeCount(obj[fallback]) : null;
            };
            const trimText = (v) => {
              if (typeof v !== 'string') return null;
              const s = v.trim();
              return s.length > 0 ? s.slice(0, 1024) : null;
            };
            const sameOriginRelPath = (rawUrl) => {
              if (!URLCtor || rawUrl === undefined || rawUrl === null) return null;
              let parsed;
              try {
                parsed = new URLCtor(String(rawUrl), typeof loc.href === 'string' ? loc.href : PAIRED_ORIGIN + '/');
              } catch (_) {
                return null;
              }
              if (parsed.origin !== PAIRED_ORIGIN) return null;
              const p = typeof parsed.pathname === 'string' && parsed.pathname.length > 0 ? parsed.pathname : '/';
              if (BASE_PATH.length === 0) return p;
              if (p === BASE_PATH) return '/';
              if (p.startsWith(BASE_PATH + '/')) return p.slice(BASE_PATH.length);
              return null;
            };
            const listenSafe = (target, type, handler) => {
              if (!target || typeof target !== 'object') return;
              if (typeof EventTarget === 'function' && target instanceof EventTarget) {
                addListener.call(target, type, handler);
              } else if (typeof target.addEventListener === 'function') {
                target.addEventListener(type, handler);
              }
            };
            const forwardChromeSummary = (raw) => {
              if (explicitLiveOverride || !isPlainObj(raw)) return;
              const sid = typeof raw.store_id === 'string'
                ? raw.store_id
                : (typeof raw.storeId === 'string' ? raw.storeId : '');
              if (sid === 'default') {
                if (primaryStoreId && primaryStoreId !== 'default') lastLiveSummaryKey = '';
                primaryStoreId = 'default';
              } else if (!primaryStoreId && sid.length > 0) {
                primaryStoreId = sid;
              }
              if (primaryStoreId && sid.length > 0 && sid !== primaryStoreId) return;

              const wfm = pickCount(raw, 'waiting_for_me_count', 'waitingForMeCount');
              const wc = pickCount(raw, 'waiting_count', 'waitingCount');
              const appr = pickCount(raw, 'open_approvals', 'openApprovals');
              const act = pickCount(raw, 'active_tasks', 'activeTasks');
              const extras = isPlainObj(raw.extras) ? raw.extras : null;
              let fly = pickCount(raw, 'flywheel_needs_you', 'flywheelNeedsYou');
              if (fly === null) fly = pickCount(extras, 'flywheel_needs_you', 'flywheelNeedsYou');
              let diff = pickCount(raw, 'diff_attention', 'diffAttention');
              if (diff === null) diff = pickCount(extras, 'diff_attention', 'diffAttention');
              const agentsObj = (isPlainObj(raw.agents_counts) ? raw.agents_counts : null)
                || (isPlainObj(raw.agentsCounts) ? raw.agentsCounts : null)
                || (extras && isPlainObj(extras.agents_counts) ? extras.agents_counts : null)
                || (extras && isPlainObj(extras.agentsCounts) ? extras.agentsCounts : null);
              const working = agentsObj ? pickCount(agentsObj, 'working', null) : null;
              const running = working === null ? pickCount(raw, 'running_agents', 'runningAgents') : null;
              const tasksObj = isPlainObj(raw.tasks) ? raw.tasks : null;
              const stageObj = tasksObj && (
                (isPlainObj(tasksObj.stage_counts) ? tasksObj.stage_counts : null)
                || (isPlainObj(tasksObj.stageCounts) ? tasksObj.stageCounts : null)
              );
              const tasksTotal = pickCount(tasksObj, 'total', null);
              let tasksDone = pickCount(stageObj, 'done', 'completed');
              if (tasksDone === null) tasksDone = pickCount(tasksObj, 'done', 'completed');
              const headline = trimText(raw.headline);
              const activeForm = trimText(raw.active_form) || trimText(raw.activeForm);

              if (
                wfm === null && wc === null && appr === null && act === null
                && fly === null && diff === null && working === null && running === null
                && tasksTotal === null && tasksDone === null
              ) {
                return;
              }

              const summary = {};
              if (wfm !== null) summary.waiting_for_me_count = wfm;
              if (wc !== null) summary.waiting_count = wc;
              if (appr !== null) summary.open_approvals = appr;
              if (act !== null) summary.active_tasks = act;
              if (fly !== null) summary.flywheel_needs_you = fly;
              if (diff !== null) summary.diff_attention = diff;
              if (working !== null) summary.agents_counts = { working };
              else if (running !== null) summary.running_agents = running;
              if (tasksTotal !== null || tasksDone !== null) {
                const tasksOut = {};
                if (tasksTotal !== null) tasksOut.total = tasksTotal;
                if (tasksDone !== null) tasksOut.stage_counts = { done: tasksDone };
                summary.tasks = tasksOut;
              }
              if (headline !== null) summary.headline = headline;
              if (activeForm !== null) summary.active_form = activeForm;

              const payload = { chromeSummary: summary, endWhenIdle: true };
              const key = stringifyJSON(payload);
              if (key === lastLiveSummaryKey) return;
              lastLiveSummaryKey = key;
              liveSyncGen += 1;
              const gen = liveSyncGen;
              liveSummaryInFlight = true;

              call('liveActivity.sync', payload, true).then((res) => {
                if (gen !== liveSyncGen) return;
                liveSummaryInFlight = false;
                liveSummaryActive = Boolean(res && res.active);
              }).catch(() => {
                if (gen !== liveSyncGen) return;
                liveSummaryInFlight = false;
                if (lastLiveSummaryKey === key) lastLiveSummaryKey = '';
              });
            };
            const handleTransportStatus = (state) => {
              if (state === 'live') {
                lastLiveSummaryKey = '';
              } else if (state === 'auth_required') {
                liveSyncGen += 1;
                explicitLiveOverride = false;
                lastLiveSummaryKey = '';
                const shouldEnd = liveSummaryActive || liveSummaryInFlight;
                liveSummaryActive = false;
                liveSummaryInFlight = false;
                if (shouldEnd) {
                  call('liveActivity.end', { reason: 'disconnect', immediate: true }, true).catch(() => {});
                }
              }
            };

            if (typeof window.SharedWorker === 'function') {
              try {
                window.SharedWorker = new Proxy(window.SharedWorker, {
                  construct(Target, argList, newTarget) {
                    const worker = reflectConstruct(Target, argList, newTarget);
                    try {
                      const rel = argList.length > 0 ? sameOriginRelPath(argList[0]) : null;
                      if (rel !== null && worker && worker.port) {
                        listenSafe(worker.port, 'message', (ev) => {
                          let msg;
                          try { msg = getMsgData(ev); } catch (_) { return; }
                          if (!isPlainObj(msg)) return;
                          if (msg.type === 'chrome_summary' && isPlainObj(msg.summary)) {
                            forwardChromeSummary(msg.summary);
                          } else if (msg.type === 'status' && typeof msg.state === 'string') {
                            handleTransportStatus(msg.state);
                          }
                        });
                      }
                    } catch (_) {}
                    return worker;
                  },
                });
              } catch (_) {}
            }

            if (typeof window.EventSource === 'function') {
              try {
                window.EventSource = new Proxy(window.EventSource, {
                  construct(Target, argList, newTarget) {
                    const es = reflectConstruct(Target, argList, newTarget);
                    try {
                      const rel = argList.length > 0 ? sameOriginRelPath(argList[0]) : null;
                      if (
                        rel !== null &&
                        (rel === '/api/events' ||
                          rel === '/api/v1/events' ||
                          /^\\/stores\\/[a-z0-9][a-z0-9_-]{0,31}\\/api\\/v1\\/events$/.test(rel))
                      ) {
                        listenSafe(es, 'open', () => { lastLiveSummaryKey = ''; });
                        listenSafe(es, 'chrome_summary', (ev) => {
                          let rawData;
                          try { rawData = getMsgData(ev); } catch (_) { return; }
                          if (typeof rawData !== 'string' || rawData.length === 0 || rawData.length > MAX_BYTES) return;
                          let parsed;
                          try { parsed = parseJSON(rawData); } catch (_) { return; }
                          forwardChromeSummary(parsed);
                        });
                      }
                    } catch (_) {}
                    return es;
                  },
                });
              } catch (_) {}
            }
          }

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
            haptics: freeze({
              trigger: (kind) => { call('haptics.trigger', { kind }).catch(() => {}); },
            }),
            statusBar: freeze({
              setStyle: (appearance) => { sendStatusBar(appearance); },
            }),
            /* __IMP_HOST_LIVE_ACTIVITY__ */
            lifecycle: freeze({
              onResume: (fn) => subscribe(listeners.resume, fn, false),
              onPause: (fn) => subscribe(listeners.pause, fn, false),
              onNetworkChange: (fn) => subscribe(listeners.network, fn, false),
              onDeepLink: (fn) => subscribe(listeners.deepLink, fn, true),
              onMemoryWarning: (fn) => subscribe(listeners.memoryWarning, fn, false),
            }),
            insets: freeze({
              get: () => makeEffectiveInsets(currentInsets, computeEffectiveKb(currentInsets.keyboard)),
              onChange: (fn) => subscribe(listeners.insets, fn, false),
            }),
            constraints: freeze({
              get: () => currentConstraints,
              onChange: (fn) => subscribe(listeners.constraints, fn, false),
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
            /* __IMP_HOST_BACKGROUND__ */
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

    /// Shared Zone A safe-area + outer-scroll resync script. Never stamps `data-imp-host` or
    /// injects `--imp-inset-kb`; `<imp-shell>` owns keyboard sizing via `visualViewport` + `100dvh`.
    public static let zoneASafeAreaSyncScript: String = """
    const root = document.documentElement;
    if (root) {
      root.style.setProperty('--imp-inset-top', top + 'px');
      root.style.setProperty('--imp-inset-right', right + 'px');
      root.style.setProperty('--imp-inset-bottom', bottom + 'px');
      root.style.setProperty('--imp-inset-left', left + 'px');
      const vv = window.visualViewport;
      const vvPan = Boolean(vv && ((vv.offsetTop || 0) > 0 || (vv.offsetLeft || 0) > 0));
      if ((!vv || vv.scale <= 1.01) && (window.scrollX !== 0 || window.scrollY !== 0 || vvPan)) {
        window.scrollTo(0, 0);
      }
      window.dispatchEvent(new Event('resize'));
    }
    """
}
