import Foundation
#if canImport(CoreFoundation)
import CoreFoundation
#endif

/// Canonical protocol, bridge, storage, and budget constants shared across the
/// iOS companion app (`specs/mobile-native.md` and `specs/offline.md`).
public enum ImpromptuConstants {
    public static let defaultBundleIdentifier = "is.suo.impromptu"
    public static let defaultAppGroupIdentifier = "group.is.suo.impromptu"
    public static let defaultAppVersion = "0.0.2754"
    public static let platformName = "ios"
    public static let serviceName = "impromptu"
    public static let urlScheme = "impromptu"

    /// Supported server discovery protocol range `[APP_MIN_PROTO, APP_MAX_PROTO]`.
    public static let appMinProtocolVersion = 1
    public static let appMaxProtocolVersion = 2

    /// Oldest paired server release serving the caret-preserving omnibox (`0.0.2690`) plus the
    /// rotation and `x-imp-ui-build-id` shell-freshness fixes (`0.0.2693`). Older servers remain
    /// usable (Zone B preserves reparented carets) and show a dismissible upgrade notice.
    public static let minRecommendedServerVersion = "0.0.2693"

    /// Tier 2 `InstanceRegistry` key in app `UserDefaults` (§3.5).
    public static let registryStorageKey = "imp.instances.v1"
    public static let registryVersion = 1
    public static let maxAliasLength = 80

    /// Tier 1 Keychain service identifiers (shared via App Group access group).
    public static let keychainService = "is.suo.impromptu.pairing.v1"
    public static let pushKeychainService = "is.suo.impromptu.push.v1"

    /// Default stateless E2EE push relay and Info.plist configuration keys.
    public static let defaultPushRelayURL = "https://push.impromptu.suo.is"
    public static let appGroupInfoPlistKey = "IMPAppGroupIdentifier"
    public static let keychainServiceInfoPlistKey = "IMPKeychainService"
    public static let pushKeychainServiceInfoPlistKey = "IMPPushKeychainService"
    public static let pushRelayURLInfoPlistKey = "IMPPushRelayURL"

    /// Background task identifier suffixes appended to the host bundle identifier.
    public static let bgAppRefreshTaskSuffix = ".refresh"
    public static let bgBundleProcessingTaskSuffix = ".bundle-stage"

    /// Share Extension, Home Screen Quick Actions, and `ImpNativeIntake` bridge identifiers.
    public static let shareExtensionBundleSuffix = ".share"
    public static let shareInboxDirectoryName = "ImpromptuShares"
    public static let nativeIntakeHandlerName = "ImpNativeIntake"
    public static let nativeActionEventName = "imp:native-action"
    public static let nativeActionPendingGlobal = "__impPendingNativeActions"
    public static let nativeActionDispatchGlobal = "__impDispatchNativeAction"

    /// Push relay, NSE, App Group delta cache, scheduler, and background outbox budgets.
    public static let pushRelayTTLMs: Int64 = 30 * 24 * 60 * 60 * 1_000
    public static let pushRelayRotationLeewayMs: Int64 = 7 * 24 * 60 * 60 * 1_000
    public static let maxPushDeltaBytes = 64 * 1024
    public static let defaultPushDeltaLimit = 50
    public static let maxStagedSyncBytes = 256 * 1024
    public static let maxStagedSyncRoots = 25
    public static let defaultStagedEventsPageLimit = 200
    public static let defaultStagedEventsBudgetBytes = 128 * 1024
    public static let defaultStagedTreeLimit = 75
    public static let defaultStagedTreeEdgeKinds = ["replies_to"]
    public static let defaultStagedTreeExcludeTags = ["superseded"]
    public static let maxStagedDeltaEntries = 8
    public static let maxStagedDeltaTotalBytes = 512 * 1024
    public static let maxStagedDeltaReplyBytes = 512 * 1024 + 16 * 1024
    public static let stagedDeltaTTLMs: Int64 = 24 * 60 * 60 * 1_000
    public static let maxBadgeCount = 999_999
    public static let nseDeltaTimeoutSeconds: TimeInterval = 5.0
    public static let nseWakeTimeoutSeconds: TimeInterval = 8.0
    public static let backgroundDeltaTimeoutSeconds: TimeInterval = 12.0
    public static let backgroundUploadTimeoutSeconds: TimeInterval = 25.0
    public static let bgAppRefreshBaseIntervalSeconds: TimeInterval = 15 * 60
    public static let bgAppRefreshConstrainedIntervalSeconds: TimeInterval = 60 * 60
    public static let bgAppRefreshMaxBackoffSeconds: TimeInterval = 4 * 60 * 60
    public static let bgBundleProcessingIntervalMs: Int64 = 6 * 60 * 60 * 1_000
    public static let maxOutboxItems = 100
    public static let maxOutboxReceipts = 200
    public static let maxOutboxBlobIdBytes = 128
    public static let maxOutboxPayloadBytes = 8 * 1024 * 1024
    public static let maxOutboxTotalBytes = 16 * 1024 * 1024

    /// Session cookie name minted by `POST /api/auth/session` (§4.2).
    public static let sessionCookieName = "imp_ui_session"
    /// Refresh `imp_ui_session` silently when expired or within 60 s of expiry (§5.4).
    public static let sessionRefreshLeewayMs: Int64 = 60_000

    /// Zone A trusted bundled shell origin & handler name.
    public static let zoneAScheme = "capacitor"
    public static let zoneAHost = "localhost"
    public static let zoneAHandlerName = "impZoneA"
    public static let zoneAEventName = "imp:zone-a"

    /// Zone B isolated `InstanceView` bridge (`imp-host-v1`, §4.4).
    public static let impHostProtocol = "imp-host-v1"
    public static let impHostBridgeVersion = 1
    public static let impHostHandlerName = "impHost"
    public static let impHostCapabilities: [String] = [
        "auth.session_v1",
        "push.v1",
        "push.relay_e2ee_v1",
        "push.relay_wake_v1",
        "background.delta_v1",
        "background.outbox_v1",
        "haptics.v1",
        "lifecycle.v1",
        "insets.v1",
        "constraints.v1",
        "status_bar.v1",
        "live_activity.v1",
        "offline.shell_warm_v1",
        "switcher.v1",
    ]
    /// Capabilities exposed in isolated, unpaired demo/Debug-host contexts:
    /// activates inline Workbench `Switch server`, safe-area insets, live low-data/low-power
    /// host constraints, live status-bar theme sync, local Dynamic Island Live Activities,
    /// and haptics, while omitting remote session auth, push, background, and offline warming.
    public static let impHostDemoCapabilities: [String] = [
        "haptics.v1",
        "insets.v1",
        "constraints.v1",
        "status_bar.v1",
        "live_activity.v1",
        "switcher.v1",
    ]

    /// Bridge envelope hygiene & rate limits (§4.4).
    public static let bridgeEnvelopeVersion = 1
    public static let maxEnvelopeBytes = 64 * 1024
    public static let maxEnvelopeDepth = 16
    public static let maxEnvelopeIdLength = 128
    public static let bridgeRatePerSecond: Double = 30
    public static let bridgeRateBurst: Double = 60
    public static let hapticsRatePerSecond: Double = 10
    public static let hapticsRateBurst: Double = 10
    public static let userActivationWindowSeconds: TimeInterval = 5.0

    /// Network & watchdog timeouts (§2.4, §3.3, §6.3).
    public static let defaultProbeTimeoutMs = 3_000
    public static let maxProbeTimeoutMs = 30_000
    public static let defaultAuthTimeoutMs = 10_000
    public static let revokeTimeoutMs = 2_000
    public static let offlineProvisionalTimeoutSeconds: TimeInterval = 5.0
    public static let offlineReadyWatchdogSeconds: TimeInterval = 8.0

    /// Offline shell warm budgets & gating (§3.3, `specs/offline.md` §4.1).
    public static let maxOfflineShellAssets = 512
    public static let maxOfflineAssetBytes: Int64 = 2 * 1024 * 1024
    public static let maxOfflineShellDecodedBytes: Int64 = 32 * 1024 * 1024
    /// Mobile / `WKWebView` JS heap and thumbnail-only blob ceilings (`specs/instant-local-ui.md` INV-PERF-MEM-01).
    public static let maxMobileJSHeapBytes: Int64 = 35 * 1024 * 1024
    public static let maxMobileThumbBlobCacheBytes: Int64 = 32 * 1024 * 1024
    public static let maxMobileThumbBlobEntryBytes: Int64 = 1 * 1024 * 1024
    public static let maxWarmTransferBytes: Int64 = 16 * 1024 * 1024
    public static let maxExpensiveWarmTransferBytes: Int64 = 8 * 1024 * 1024
    public static let lowStorageThresholdBytes: Int64 = 250 * 1024 * 1024
    public static let warmRecheckIntervalMs: Int64 = 24 * 60 * 60 * 1_000
    public static let warmDebounceMs: Int64 = 10_000
    public static let warmCooldownMs: Int64 = 30_000
    public static let warmBackoffBaseMs: Int64 = 30_000
    public static let warmBackoffMaxMs: Int64 = 15 * 60 * 1_000
    public static let maxQueuedOutboxCount = 10_000

    /// Bounded warm Zone B `InstanceView` LRU capacity (§2.4: 1–2 instances).
    public static let minInstanceViewLRUCapacity = 1
    public static let maxInstanceViewLRUCapacity = 2

    /// Content-hashed live UI hot-reload constants (§2.5–§2.6).
    public static let bundledUIBundleDirectory = "ui-bundle"
    public static let bundledZoneADirectory = "www"
    public static let zoneAEntryPointFile = "index.html"
    public static let uiBundleZoneAEntryPointPath = "www/index.html"
    public static let uiBundleManifestFile = "ui-bundle-manifest.json"
    public static let uiBundleSchemaVersion = 1
    public static let uiBundleBootTimeoutSeconds: TimeInterval = 4.0
    public static let uiBundleFetchTimeoutSeconds: TimeInterval = 15.0
    public static let maxUIBundleFiles = 2_048
    public static let maxUIBundleFileBytes: UInt64 = 4 * 1024 * 1024
    public static let maxUIBundleTotalBytes: UInt64 = 64 * 1024 * 1024
    public static let maxUIVersionLength = 64
    public static let maxUIBundleETagBytes = 512
    /// Hex-encoded 32-byte Ed25519 verifying key in `Info.plist` for signed OTA UI bundles.
    public static let uiBundlePublicKeyInfoPlistKey = "IMPUIBundlePublicKeyHex"
    /// Default pinned 32-byte Ed25519 public verifying key (64 lowercase hex chars) matching
    /// `vars.IMP_UI_BUNDLE_PUBLIC_KEY_HEX` for the signed GitHub Pages OTA release feed.
    public static let defaultUIBundlePublicKeyHex =
        "4e6c295d804eb771587d8c71366f4c627a9428dffdea19aa9abd433b223abb15"
    /// Optional default HTTPS `ui-bundle-manifest.json` URL in `Info.plist`.
    public static let uiBundleManifestURLInfoPlistKey = "IMPUIBundleManifestURL"
    /// Default single-origin HTTPS OTA `ui-bundle-manifest.json` endpoint published via GitHub Pages
    /// (custom domain directly, avoiding `danielsuo.github.io`'s cross-origin 301 redirect).
    public static let defaultUIBundleManifestURL =
        "https://www.danielsuo.com/impromptu/ui-bundle/ui-bundle-manifest.json"
    /// Minimum cooldown between unattended foreground OTA UI bundle checks (30 s).
    public static let uiBundleAutoCheckMinIntervalSeconds: TimeInterval = 30.0
    /// Bounded concurrency for downloading verified OTA UI bundle assets.
    public static let maxUIBundleFetchConcurrency = 6

    /// Maximum JavaScript safe integer (`2^53 - 1`).
    public static let maxSafeJSInteger: Int64 = 9_007_199_254_740_991

    /// Prototype-pollution keys rejected on every bridge envelope & JSON boundary.
    public static let forbiddenProtoKeys: Set<String> = [
        "__proto__",
        "constructor",
        "prototype",
    ]

    /// Tier 1 secret keys strictly forbidden from Tier 2 `InstanceRegistry` and JS replies.
    public static let forbiddenTier1Keys: Set<String> = [
        "access_token",
        "refresh_token",
        "accessToken",
        "refreshToken",
        "relay_token",
        "revoke_secret",
        "sender_tag",
        "live_activity_token",
        "push_token",
        "private_key",
        "hpke_private_key",
        "proxy_headers",
        "auth_token",
        "imp_ui_session",
        "imp_ui_device",
        "__Host-imp_ui_session",
        "__Host-imp_ui_device",
    ]

    /// Headers that user-configured per-instance SSO proxy headers may never override.
    public static let reservedProxyHeaderNames: Set<String> = [
        "authorization",
        "cookie",
        "host",
        "origin",
        "content-length",
        "content-type",
        "transfer-encoding",
        "connection",
        "idempotency-key",
    ]
}

/// Errors produced when validating untrusted JSON payloads at a bridge or storage boundary.
public enum JSONValidationError: Error, Equatable, Sendable {
    case invalidUTF8
    case invalidJSON
    case maxBytesExceeded(limit: Int)
    case maxDepthExceeded(limit: Int)
    case forbiddenProtoKey(String)
    case forbiddenTier1Key(String)
    case nonFiniteNumber
    case unsupportedType
    case cycleDetected
}

/// Strict, `Sendable`, plain-JSON value preserving exact `null`, `bool`, and `Int64`
/// distinctions across Swift, `JSONSerialization`, and `WKScriptMessageHandlerWithReply`.
public enum JSONValue: Equatable, Sendable {
    case null
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public var objectValue: [String: JSONValue]? {
        if case let .object(dict) = self { return dict }
        return nil
    }

    public var arrayValue: [JSONValue]? {
        if case let .array(items) = self { return items }
        return nil
    }

    public var stringValue: String? {
        if case let .string(value) = self { return value }
        return nil
    }

    public var boolValue: Bool? {
        if case let .bool(value) = self { return value }
        return nil
    }

    public var isNull: Bool {
        if case .null = self { return true }
        return false
    }

    /// Returns an exact safe integer (`|n| <= 2^53 - 1`), rejecting booleans, NaN, and fractions.
    public var safeInt64Value: Int64? {
        switch self {
        case let .int(value):
            guard value >= -ImpromptuConstants.maxSafeJSInteger,
                  value <= ImpromptuConstants.maxSafeJSInteger else {
                return nil
            }
            return value
        case let .double(value):
            guard value.isFinite,
                  value.rounded(.towardZero) == value,
                  value >= Double(-ImpromptuConstants.maxSafeJSInteger),
                  value <= Double(ImpromptuConstants.maxSafeJSInteger) else {
                return nil
            }
            return Int64(value)
        default:
            return nil
        }
    }

    public var finiteDoubleValue: Double? {
        switch self {
        case let .int(value):
            return Double(value)
        case let .double(value):
            return value.isFinite ? value : nil
        default:
            return nil
        }
    }

    /// Parses raw UTF-8 JSON bytes with strict byte-size, nesting-depth, and key guards.
    public static func parse(
        data: Data,
        maxBytes: Int = ImpromptuConstants.maxEnvelopeBytes,
        maxDepth: Int = ImpromptuConstants.maxEnvelopeDepth,
        rejectTier1Keys: Bool = false
    ) throws -> JSONValue {
        guard data.count <= maxBytes else {
            throw JSONValidationError.maxBytesExceeded(limit: maxBytes)
        }
        // Pre-scan structural nesting depth on raw UTF-8 bytes before invoking JSONSerialization
        // so deeply nested malicious inputs cannot overflow the parser stack.
        try prescanDepth(data: data, maxDepth: maxDepth)
        let raw: Any
        do {
            raw = try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
        } catch {
            throw JSONValidationError.invalidJSON
        }
        return try fromFoundation(
            raw,
            maxBytes: maxBytes,
            maxDepth: maxDepth,
            rejectTier1Keys: rejectTier1Keys,
            verifyEncodedSize: false
        )
    }

    /// Validates and converts an arbitrary `WKScriptMessage.body` / Foundation value into `JSONValue`.
    public static func fromFoundation(
        _ raw: Any,
        maxBytes: Int = ImpromptuConstants.maxEnvelopeBytes,
        maxDepth: Int = ImpromptuConstants.maxEnvelopeDepth,
        rejectTier1Keys: Bool = false,
        verifyEncodedSize: Bool = true
    ) throws -> JSONValue {
        var budget = 0
        var activeObjects = Set<ObjectIdentifier>()
        let value = try convert(
            raw,
            depth: 0,
            maxDepth: maxDepth,
            maxBytes: maxBytes,
            rejectTier1Keys: rejectTier1Keys,
            budget: &budget,
            activeObjects: &activeObjects
        )
        if verifyEncodedSize {
            let encoded = try value.encodeData()
            if encoded.count > maxBytes {
                throw JSONValidationError.maxBytesExceeded(limit: maxBytes)
            }
        }
        return value
    }

    /// Converts to a Foundation object suitable for `WKScriptMessageHandlerWithReply`
    /// and `JSONSerialization`, preserving explicit `NSNull()` and `Bool`.
    public func toFoundation() -> Any {
        switch self {
        case .null:
            return NSNull()
        case let .bool(value):
            return NSNumber(value: value)
        case let .int(value):
            return NSNumber(value: value)
        case let .double(value):
            return NSNumber(value: value)
        case let .string(value):
            return value
        case let .array(items):
            return items.map { $0.toFoundation() }
        case let .object(dict):
            var out: [String: Any] = [:]
            out.reserveCapacity(dict.count)
            for (key, value) in dict {
                out[key] = value.toFoundation()
            }
            return out
        }
    }

    /// Serializes deterministically (sorted keys) to UTF-8 JSON bytes.
    public func encodeData() throws -> Data {
        var out = String()
        try appendJSON(to: &out)
        guard let data = out.data(using: .utf8) else {
            throw JSONValidationError.invalidUTF8
        }
        return data
    }

    /// Serializes deterministically (sorted keys) to a UTF-8 JSON string.
    public func encodeString() throws -> String {
        var out = String()
        try appendJSON(to: &out)
        return out
    }

    /// Re-validates an already-constructed `JSONValue` for size, depth, and forbidden keys
    /// (used before sending native replies back across a WebView boundary).
    public func validate(
        maxBytes: Int = ImpromptuConstants.maxEnvelopeBytes,
        maxDepth: Int = ImpromptuConstants.maxEnvelopeDepth,
        rejectTier1Keys: Bool = false
    ) throws {
        try validateNode(depth: 0, maxDepth: maxDepth, rejectTier1Keys: rejectTier1Keys)
        let data = try encodeData()
        if data.count > maxBytes {
            throw JSONValidationError.maxBytesExceeded(limit: maxBytes)
        }
    }

    private func validateNode(depth: Int, maxDepth: Int, rejectTier1Keys: Bool) throws {
        if depth > maxDepth {
            throw JSONValidationError.maxDepthExceeded(limit: maxDepth)
        }
        switch self {
        case .null, .bool, .int, .string:
            return
        case let .double(value):
            if !value.isFinite {
                throw JSONValidationError.nonFiniteNumber
            }
        case let .array(items):
            for item in items {
                try item.validateNode(depth: depth + 1, maxDepth: maxDepth, rejectTier1Keys: rejectTier1Keys)
            }
        case let .object(dict):
            for (key, value) in dict {
                if ImpromptuConstants.forbiddenProtoKeys.contains(key) {
                    throw JSONValidationError.forbiddenProtoKey(key)
                }
                if rejectTier1Keys && ImpromptuConstants.forbiddenTier1Keys.contains(key) {
                    throw JSONValidationError.forbiddenTier1Key(key)
                }
                try value.validateNode(depth: depth + 1, maxDepth: maxDepth, rejectTier1Keys: rejectTier1Keys)
            }
        }
    }

    private func appendJSON(to out: inout String) throws {
        switch self {
        case .null:
            out.append("null")
        case let .bool(value):
            out.append(value ? "true" : "false")
        case let .int(value):
            out.append(String(value))
        case let .double(value):
            guard value.isFinite else {
                throw JSONValidationError.nonFiniteNumber
            }
            out.append(String(value))
        case let .string(value):
            Self.appendEscapedString(value, to: &out)
        case let .array(items):
            out.append("[")
            for (index, item) in items.enumerated() {
                if index > 0 { out.append(",") }
                try item.appendJSON(to: &out)
            }
            out.append("]")
        case let .object(dict):
            out.append("{")
            var first = true
            for key in dict.keys.sorted() {
                guard let value = dict[key] else { continue }
                if !first { out.append(",") }
                first = false
                Self.appendEscapedString(key, to: &out)
                out.append(":")
                try value.appendJSON(to: &out)
            }
            out.append("}")
        }
    }

    static func appendEscapedString(_ value: String, to out: inout String) {
        out.append("\"")
        for scalar in value.unicodeScalars {
            switch scalar.value {
            case 0x22: out.append("\\\"")
            case 0x5C: out.append("\\\\")
            case 0x08: out.append("\\b")
            case 0x0C: out.append("\\f")
            case 0x0A: out.append("\\n")
            case 0x0D: out.append("\\r")
            case 0x09: out.append("\\t")
            case 0x00..<0x20:
                out.append(String(format: "\\u%04x", scalar.value))
            case 0x2028:
                out.append("\\u2028")
            case 0x2029:
                out.append("\\u2029")
            default:
                out.unicodeScalars.append(scalar)
            }
        }
        out.append("\"")
    }

    private static func prescanDepth(data: Data, maxDepth: Int) throws {
        var inString = false
        var escaped = false
        var depth = 0
        for byte in data {
            if inString {
                if escaped {
                    escaped = false
                } else if byte == 0x5C {
                    escaped = true
                } else if byte == 0x22 {
                    inString = false
                }
                continue
            }
            switch byte {
            case 0x22:
                inString = true
            case 0x7B, 0x5B: // '{' or '['
                // Root container sits at depth 0; its children sit at depth 1.
                if depth > maxDepth {
                    throw JSONValidationError.maxDepthExceeded(limit: maxDepth)
                }
                depth += 1
            case 0x7D, 0x5D: // '}' or ']'
                if depth > 0 { depth -= 1 }
            default:
                break
            }
        }
    }

    private static func addBudget(_ delta: Int, to budget: inout Int, maxBytes: Int) throws {
        let (next, overflow) = budget.addingReportingOverflow(delta)
        if overflow || next > maxBytes {
            throw JSONValidationError.maxBytesExceeded(limit: maxBytes)
        }
        budget = next
    }

    private static func convert(
        _ raw: Any,
        depth: Int,
        maxDepth: Int,
        maxBytes: Int,
        rejectTier1Keys: Bool,
        budget: inout Int,
        activeObjects: inout Set<ObjectIdentifier>
    ) throws -> JSONValue {
        if depth > maxDepth {
            throw JSONValidationError.maxDepthExceeded(limit: maxDepth)
        }
        if raw is NSNull {
            try addBudget(4, to: &budget, maxBytes: maxBytes)
            return .null
        }
        if let string = raw as? String {
            try addBudget(string.utf8.count + 2, to: &budget, maxBytes: maxBytes)
            return .string(string)
        }
        #if !canImport(Darwin)
        if let boolValue = raw as? Bool {
            try addBudget(boolValue ? 4 : 5, to: &budget, maxBytes: maxBytes)
            return .bool(boolValue)
        }
        if let intValue = raw as? Int {
            try addBudget(1, to: &budget, maxBytes: maxBytes)
            return .int(Int64(intValue))
        }
        if let int64Value = raw as? Int64 {
            try addBudget(1, to: &budget, maxBytes: maxBytes)
            return .int(int64Value)
        }
        if let doubleValue = raw as? Double {
            guard doubleValue.isFinite else {
                throw JSONValidationError.nonFiniteNumber
            }
            try addBudget(1, to: &budget, maxBytes: maxBytes)
            if doubleValue.rounded(.towardZero) == doubleValue,
               doubleValue >= Double(-ImpromptuConstants.maxSafeJSInteger),
               doubleValue <= Double(ImpromptuConstants.maxSafeJSInteger) {
                return .int(Int64(doubleValue))
            }
            return .double(doubleValue)
        }
        #endif
        if let number = raw as? NSNumber {
            if isBooleanNumber(number) {
                let flag = number.boolValue
                try addBudget(flag ? 4 : 5, to: &budget, maxBytes: maxBytes)
                return .bool(flag)
            }
            let doubleValue = number.doubleValue
            guard doubleValue.isFinite else {
                throw JSONValidationError.nonFiniteNumber
            }
            if isIntegerNumber(number) {
                let intValue = number.int64Value
                try addBudget(1, to: &budget, maxBytes: maxBytes)
                return .int(intValue)
            }
            if doubleValue.rounded(.towardZero) == doubleValue,
               doubleValue >= Double(-ImpromptuConstants.maxSafeJSInteger),
               doubleValue <= Double(ImpromptuConstants.maxSafeJSInteger) {
                try addBudget(1, to: &budget, maxBytes: maxBytes)
                return .int(Int64(doubleValue))
            }
            try addBudget(1, to: &budget, maxBytes: maxBytes)
            return .double(doubleValue)
        }
        if let dict = raw as? NSDictionary {
            let oid = ObjectIdentifier(dict)
            guard activeObjects.insert(oid).inserted else {
                throw JSONValidationError.cycleDetected
            }
            defer { activeObjects.remove(oid) }
            try addBudget(2, to: &budget, maxBytes: maxBytes)
            var out: [String: JSONValue] = [:]
            out.reserveCapacity(dict.count)
            var first = true
            for (rawKey, rawVal) in dict {
                guard let key = rawKey as? String else {
                    throw JSONValidationError.unsupportedType
                }
                if ImpromptuConstants.forbiddenProtoKeys.contains(key) {
                    throw JSONValidationError.forbiddenProtoKey(key)
                }
                if rejectTier1Keys && ImpromptuConstants.forbiddenTier1Keys.contains(key) {
                    throw JSONValidationError.forbiddenTier1Key(key)
                }
                try addBudget(key.utf8.count + (first ? 3 : 4), to: &budget, maxBytes: maxBytes)
                first = false
                out[key] = try convert(
                    rawVal,
                    depth: depth + 1,
                    maxDepth: maxDepth,
                    maxBytes: maxBytes,
                    rejectTier1Keys: rejectTier1Keys,
                    budget: &budget,
                    activeObjects: &activeObjects
                )
            }
            return .object(out)
        }
        if let dict = raw as? [String: Any] {
            try addBudget(2, to: &budget, maxBytes: maxBytes)
            var out: [String: JSONValue] = [:]
            out.reserveCapacity(dict.count)
            var first = true
            for (key, rawVal) in dict {
                if ImpromptuConstants.forbiddenProtoKeys.contains(key) {
                    throw JSONValidationError.forbiddenProtoKey(key)
                }
                if rejectTier1Keys && ImpromptuConstants.forbiddenTier1Keys.contains(key) {
                    throw JSONValidationError.forbiddenTier1Key(key)
                }
                try addBudget(key.utf8.count + (first ? 3 : 4), to: &budget, maxBytes: maxBytes)
                first = false
                out[key] = try convert(
                    rawVal,
                    depth: depth + 1,
                    maxDepth: maxDepth,
                    maxBytes: maxBytes,
                    rejectTier1Keys: rejectTier1Keys,
                    budget: &budget,
                    activeObjects: &activeObjects
                )
            }
            return .object(out)
        }
        if let array = raw as? NSArray {
            let oid = ObjectIdentifier(array)
            guard activeObjects.insert(oid).inserted else {
                throw JSONValidationError.cycleDetected
            }
            defer { activeObjects.remove(oid) }
            try addBudget(2, to: &budget, maxBytes: maxBytes)
            var out: [JSONValue] = []
            out.reserveCapacity(array.count)
            for (index, item) in array.enumerated() {
                if index > 0 {
                    try addBudget(1, to: &budget, maxBytes: maxBytes)
                }
                out.append(try convert(
                    item,
                    depth: depth + 1,
                    maxDepth: maxDepth,
                    maxBytes: maxBytes,
                    rejectTier1Keys: rejectTier1Keys,
                    budget: &budget,
                    activeObjects: &activeObjects
                ))
            }
            return .array(out)
        }
        if let array = raw as? [Any] {
            try addBudget(2, to: &budget, maxBytes: maxBytes)
            var out: [JSONValue] = []
            out.reserveCapacity(array.count)
            for (index, item) in array.enumerated() {
                if index > 0 {
                    try addBudget(1, to: &budget, maxBytes: maxBytes)
                }
                out.append(try convert(
                    item,
                    depth: depth + 1,
                    maxDepth: maxDepth,
                    maxBytes: maxBytes,
                    rejectTier1Keys: rejectTier1Keys,
                    budget: &budget,
                    activeObjects: &activeObjects
                ))
            }
            return .array(out)
        }
        throw JSONValidationError.unsupportedType
    }

    private static func isBooleanNumber(_ number: NSNumber) -> Bool {
        #if canImport(Darwin)
        return CFGetTypeID(number) == CFBooleanGetTypeID()
        #else
        if let data = try? JSONSerialization.data(withJSONObject: [number]),
           let text = String(data: data, encoding: .utf8) {
            return text == "[true]" || text == "[false]"
        }
        return false
        #endif
    }

    private static func isIntegerNumber(_ number: NSNumber) -> Bool {
        let code = String(cString: number.objCType)
        switch code {
        case "c", "i", "s", "l", "q", "C", "I", "S", "L":
            return true
        case "Q":
            return number.uint64Value <= UInt64(Int64.max)
        default:
            return false
        }
    }
}

/// Deterministic wall-clock epoch-millisecond helper.
public enum EpochClock {
    public static func nowMs() -> Int64 {
        Int64((Date().timeIntervalSince1970 * 1_000.0).rounded(.towardZero))
    }
}
