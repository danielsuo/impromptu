import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Canonical bounds for iOS Home Screen Quick Actions, the `ImpromptuShare` App Group
/// staging inbox, and the `ImpNativeIntake` JS bridge (shared 1:1 with Android).
public enum NativeIntakeLimits {
    public static let manifestVersion = 1
    public static let maxShareItems = 10
    public static let maxShareItemBytes: Int64 = 25 * 1024 * 1024
    public static let maxShareTotalBytes: Int64 = 50 * 1024 * 1024
    public static let maxInlineTextBytes = 32 * 1024
    /// Caps JSON-escaped inline text so worst-case escaping (`"` / `\`) still keeps
    /// the emitted `NativeAction` payload strictly within `maxActionPayloadBytes`.
    public static let maxInlineTextEncodedBytes = 40 * 1024
    public static let maxTitleBytes = 512
    public static let maxURLBytes = 8 * 1024
    public static let maxIncomingURLBytes = 128
    public static let maxManifestBytes = 128 * 1024
    public static let maxFilenameBytes = 128
    public static let maxExtensionBytes = 16
    public static let maxMIMEBytes = 128
    /// Streaming copy buffer kept small for the 120 MiB iOS Share Extension memory ceiling.
    public static let copyChunkBytes = 64 * 1024
    public static let defaultReadChunkBytes = 1_048_576
    public static let maxReadChunkBytes = 2_097_152
    /// Fits a 2 MiB base64 chunk (2,796,204 bytes) plus JSON metadata.
    public static let maxReadReplyBytes = 3 * 1024 * 1024
    public static let maxActionPayloadBytes = ImpromptuConstants.maxEnvelopeBytes
    public static let maxPendingActions = 32
    public static let maxDrainReplyBytes = maxPendingActions * maxActionPayloadBytes + 4 * 1024
    public static let maxSeenShareIds = 256
    public static let shareTTLSeconds: TimeInterval = 24 * 60 * 60
    public static let shareTTLMs: Int64 = 24 * 60 * 60 * 1_000
    public static let overflowTextFilename = "shared-text.txt"
    public static let defaultMIMEType = "application/octet-stream"
}

/// Home Screen icon long-press Quick Actions (`UIApplicationShortcutItems`) and
/// `impromptu://action/{record,capture,search}` deep links.
public enum NativeShortcutAction: String, CaseIterable, Codable, Equatable, Sendable {
    case record
    case capture
    case search

    public var title: String {
        switch self {
        case .record: return "Start Recording"
        case .capture: return "Quick Capture"
        case .search: return "Search"
        }
    }

    public var symbolName: String {
        switch self {
        case .record: return "mic.fill"
        case .capture: return "square.and.pencil"
        case .search: return "magnifyingglass"
        }
    }

    public func shortcutItemType(
        bundleIdentifier: String = ImpromptuConstants.defaultBundleIdentifier
    ) -> String {
        "\(bundleIdentifier).shortcut.\(rawValue)"
    }

    public static func fromShortcutItemType(
        _ raw: String,
        bundleIdentifier: String = ImpromptuConstants.defaultBundleIdentifier
    ) -> NativeShortcutAction? {
        let trimmedBundle = bundleIdentifier.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedBundle.isEmpty else { return nil }
        let prefix = "\(trimmedBundle).shortcut."
        guard raw.hasPrefix(prefix) else { return nil }
        return NativeShortcutAction(rawValue: String(raw.dropFirst(prefix.count)))
    }

    /// Resolves at most one cold-launch shortcut action when UIKit supplies
    /// `connectionOptions.shortcutItem`, `launchOptions[.shortcutItem]`, or both,
    /// preventing duplicate cold-start dispatch.
    public static func resolveColdLaunch(
        connectionShortcutType: String?,
        launchShortcutType: String?,
        bundleIdentifier: String = ImpromptuConstants.defaultBundleIdentifier
    ) -> NativeShortcutAction? {
        if let connectionShortcutType,
           let action = fromShortcutItemType(connectionShortcutType, bundleIdentifier: bundleIdentifier) {
            return action
        }
        if let launchShortcutType {
            return fromShortcutItemType(launchShortcutType, bundleIdentifier: bundleIdentifier)
        }
        return nil
    }

    /// Strictly parses `impromptu://action/{record,capture,search}` with no credentials,
    /// port, query, fragment, trailing slash, or percent-encoded path segments.
    public static func parseActionURL(_ url: URL) -> NativeShortcutAction? {
        guard let components = NativeIntakeURLParsing.strictComponents(url, expectedHost: "action"),
              components.percentEncodedQuery == nil else {
            return nil
        }
        switch components.percentEncodedPath {
        case "/record": return .record
        case "/capture": return .capture
        case "/search": return .search
        default: return nil
        }
    }
}

/// Builder and strict parser for `impromptu://share?id=<uuid>` handoff URLs.
public enum ShareIntakeURL {
    public static func make(id: String) -> URL? {
        guard let canonical = try? ShareInboxStore.validateShareId(id) else { return nil }
        var components = URLComponents()
        components.scheme = ImpromptuConstants.urlScheme
        components.host = "share"
        components.queryItems = [URLQueryItem(name: "id", value: canonical)]
        return components.url
    }

    /// Strictly parses `impromptu://share?id=<uuid>` (canonical UUIDv4, normalized lowercase).
    public static func parse(_ url: URL) -> String? {
        guard let components = NativeIntakeURLParsing.strictComponents(url, expectedHost: "share") else {
            return nil
        }
        let path = components.percentEncodedPath
        guard path.isEmpty || path == "/",
              let items = components.percentEncodedQueryItems,
              items.count == 1,
              items[0].name == "id",
              let rawId = items[0].value else {
            return nil
        }
        return try? ShareInboxStore.validateShareId(rawId)
    }
}

private enum NativeIntakeURLParsing {
    static func strictComponents(_ url: URL, expectedHost: String) -> URLComponents? {
        let raw = url.absoluteString
        guard !raw.isEmpty, raw.utf8.count <= NativeIntakeLimits.maxIncomingURLBytes else {
            return nil
        }
        for scalar in raw.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F || scalar.value == 0x5C {
                return nil
            }
        }
        guard let components = URLComponents(string: raw),
              components.scheme?.caseInsensitiveCompare(ImpromptuConstants.urlScheme) == .orderedSame,
              components.percentEncodedHost?.caseInsensitiveCompare(expectedHost) == .orderedSame,
              components.user == nil,
              components.password == nil,
              components.port == nil,
              components.percentEncodedFragment == nil else {
            return nil
        }
        // Reject empty userinfo (`impromptu://@action/record`) or empty port (`impromptu://action:/record`).
        if let schemeRange = raw.range(of: "://") {
            let afterScheme = raw[schemeRange.upperBound...]
            let authorityEnd = afterScheme.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" })
                ?? afterScheme.endIndex
            let authority = afterScheme[..<authorityEnd]
            if authority.contains("@") || authority.contains(":") {
                return nil
            }
        } else {
            return nil
        }
        return components
    }
}

/// Typed errors for App Group share staging, reading, cleanup, and bridge authorization.
public enum ShareIntakeError: Error, Equatable, Sendable, CustomStringConvertible {
    case appGroupUnavailable(String)
    case invalidShareId(String)
    case invalidPath(String)
    case invalidMIME(String)
    case invalidManifest(String)
    case shareNotFound(String)
    case itemNotFound(String)
    case shareUnauthorized
    case tooManyItems(max: Int)
    case itemTooLarge(maxBytes: Int64)
    case totalTooLarge(maxBytes: Int64)
    case emptyShare
    case invalidReadRange(String)
    case symlinkRejected
    case notRegularFile
    case cancelled
    case lockedBeforeFirstUnlock
    case ioFailure(String)

    public var code: String {
        switch self {
        case .appGroupUnavailable: return "app_group_unavailable"
        case .invalidShareId: return "invalid_share_id"
        case .invalidPath, .symlinkRejected: return "invalid_path"
        case .invalidMIME: return "invalid_mime"
        case .invalidManifest: return "invalid_manifest"
        case .shareNotFound: return "share_not_found"
        case .itemNotFound: return "item_not_found"
        case .shareUnauthorized: return "unauthorized_share"
        case .tooManyItems: return "too_many_items"
        case .itemTooLarge: return "item_too_large"
        case .totalTooLarge: return "total_too_large"
        case .emptyShare: return "empty_share"
        case .invalidReadRange: return "invalid_envelope"
        case .notRegularFile: return "invalid_attachment"
        case .cancelled: return "cancelled"
        case .lockedBeforeFirstUnlock: return "storage_locked"
        case .ioFailure: return "io_error"
        }
    }

    public var description: String {
        switch self {
        case let .appGroupUnavailable(group):
            return "App Group container '\(group)' is unavailable (verify signing and App Groups entitlement)."
        case let .invalidShareId(id):
            return "Invalid share id '\(id)' (expected canonical UUIDv4)."
        case let .invalidPath(path):
            return "Invalid staged share item path '\(path)'."
        case let .invalidMIME(mime):
            return "Invalid MIME type '\(mime)'."
        case let .invalidManifest(reason):
            return "Invalid staged share manifest: \(reason)."
        case let .shareNotFound(id):
            return "Staged share '\(id)' was not found or has expired."
        case let .itemNotFound(path):
            return "Staged share item '\(path)' was not found."
        case .shareUnauthorized:
            return "This surface is not authorized to access the requested share."
        case let .tooManyItems(max):
            return "Share exceeds the maximum of \(max) items."
        case let .itemTooLarge(maxBytes):
            return "Shared attachment exceeds the \(maxBytes / (1024 * 1024)) MiB per-item limit."
        case let .totalTooLarge(maxBytes):
            return "Shared attachments exceed the \(maxBytes / (1024 * 1024)) MiB total limit."
        case .emptyShare:
            return "No supported content was found to share."
        case let .invalidReadRange(reason):
            return "Invalid read range: \(reason)."
        case .symlinkRejected:
            return "Refusing symlinked share staging path."
        case .notRegularFile:
            return "Shared attachment is not a regular file."
        case .cancelled:
            return "Share staging was cancelled."
        case .lockedBeforeFirstUnlock:
            return "Shared storage is unavailable while the device is locked before first unlock."
        case let .ioFailure(message):
            return "Share staging I/O failed: \(message)."
        }
    }

    /// Concise message safe to display in the Share Extension UI without leaking filesystem paths.
    public var userFacingMessage: String {
        switch self {
        case .appGroupUnavailable:
            return "Shared storage is unavailable in this build. Check the App Group signing configuration and try again."
        case let .tooManyItems(max):
            return "You can share up to \(max) items at a time."
        case let .itemTooLarge(maxBytes):
            return "This attachment is larger than the \(maxBytes / (1024 * 1024)) MB limit."
        case let .totalTooLarge(maxBytes):
            return "These attachments exceed the \(maxBytes / (1024 * 1024)) MB total limit."
        case .notRegularFile:
            return "Folders and special files cannot be shared directly."
        case .lockedBeforeFirstUnlock:
            return "Unlock your device and try sharing again."
        case .emptyShare:
            return "Nothing supported was found to share into Impromptu."
        case .cancelled:
            return "Sharing was cancelled."
        default:
            return "Impromptu could not prepare the shared item. Please try again."
        }
    }

    static func classify(_ error: Error) -> ShareIntakeError {
        if let existing = error as? ShareIntakeError {
            return existing
        }
        let ns = error as NSError
        if (ns.domain == NSCocoaErrorDomain && (ns.code == NSFileReadNoPermissionError || ns.code == NSFileWriteNoPermissionError))
            || (ns.domain == NSPOSIXErrorDomain && (ns.code == Int(EPERM) || ns.code == Int(EACCES))) {
            return .lockedBeforeFirstUnlock
        }
        if ns.domain == NSPOSIXErrorDomain && ns.code == Int(ELOOP) {
            return .symlinkRejected
        }
        return .ioFailure(ns.localizedDescription)
    }

    static func classifyPOSIX(_ code: Int32, context: String) -> ShareIntakeError {
        switch code {
        case ELOOP:
            return .symlinkRejected
        case EPERM, EACCES:
            return .lockedBeforeFirstUnlock
        default:
            return .ioFailure("\(context) (errno \(code))")
        }
    }
}

/// Metadata for a single staged attachment inside `ImpromptuShares/<id>/`.
/// `path` is always a collision-free, share-relative sanitized filename (no slashes or OS paths).
public struct SharedItem: Codable, Equatable, Sendable {
    public let mime: String
    public let name: String
    public let size: Int64
    public let path: String

    public init(mime: String, name: String, size: Int64, path: String) {
        self.mime = mime
        self.name = name
        self.size = size
        self.path = path
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "mime": .string(mime),
            "name": .string(name),
            "size": .int(size),
            "path": .string(path),
        ])
    }
}

/// On-disk `share-<uuid>.json` manifest stored atomically in the App Group inbox.
public struct SharePayload: Codable, Equatable, Sendable {
    public let v: Int
    public let id: String
    public let createdAtMs: Int64
    public let text: String?
    public let url: String?
    public let title: String?
    public let items: [SharedItem]

    public init(
        v: Int = NativeIntakeLimits.manifestVersion,
        id: String,
        createdAtMs: Int64,
        text: String? = nil,
        url: String? = nil,
        title: String? = nil,
        items: [SharedItem] = []
    ) {
        self.v = v
        self.id = id
        self.createdAtMs = createdAtMs
        self.text = text
        self.url = url
        self.title = title
        self.items = items
    }

    /// Emits the canonical 1:1 wire shape `{ type: "share", id, text?, url?, title?, items }`.
    public func toActionJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "type": .string("share"),
            "id": .string(id),
            "items": .array(items.map { $0.toJSONValue() }),
        ]
        if let text, !text.isEmpty {
            obj["text"] = .string(text)
        }
        if let url, !url.isEmpty {
            obj["url"] = .string(url)
        }
        if let title, !title.isEmpty {
            obj["title"] = .string(title)
        }
        return .object(obj)
    }
}

/// Chunk returned by `ImpNativeIntake.readShareItem({ id, path, offset?, length? })`.
public struct ShareItemChunk: Equatable, Sendable {
    public let base64: String
    public let offset: Int64
    public let bytesRead: Int
    public let size: Int64
    public let eof: Bool
    public let mime: String
    public let name: String

    public func toJSONValue() -> JSONValue {
        .object([
            "base64": .string(base64),
            "offset": .int(offset),
            "bytesRead": .int(Int64(bytesRead)),
            "size": .int(size),
            "eof": .bool(eof),
            "mime": .string(mime),
            "name": .string(name),
        ])
    }
}

/// Canonical native-to-web action emitted over `window.__impPendingNativeActions`,
/// `window.__impDispatchNativeAction`, and `CustomEvent('imp:native-action')`.
public enum NativeAction: Equatable, Sendable {
    case shortcut(NativeShortcutAction)
    case share(SharePayload)

    public var shareId: String? {
        if case let .share(payload) = self {
            return payload.id
        }
        return nil
    }

    public func toJSONValue() -> JSONValue {
        switch self {
        case let .shortcut(action):
            return .object([
                "type": .string("shortcut"),
                "action": .string(action.rawValue),
            ])
        case let .share(payload):
            return payload.toActionJSONValue()
        }
    }
}

/// Pure filename, MIME, text, and URL normalization helpers for shared payloads.
public enum ShareSanitizer {
    private static let allowedMIMETopLevelTypes: Set<String> = [
        "text", "image", "audio", "video", "application", "font", "model", "message",
    ]

    public static func validateMIME(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !trimmed.isEmpty, trimmed.utf8.count <= NativeIntakeLimits.maxMIMEBytes else {
            throw ShareIntakeError.invalidMIME(raw)
        }
        let parts = trimmed.split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 2 else {
            throw ShareIntakeError.invalidMIME(raw)
        }
        let type = String(parts[0])
        let subtype = String(parts[1])
        guard allowedMIMETopLevelTypes.contains(type),
              !subtype.isEmpty,
              isValidMIMEToken(subtype) else {
            throw ShareIntakeError.invalidMIME(raw)
        }
        return "\(type)/\(subtype)"
    }

    public static func sanitizeIncomingMIME(_ raw: String?) -> String {
        guard let raw else { return NativeIntakeLimits.defaultMIMEType }
        let base = raw.split(separator: ";", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
        return (try? validateMIME(base)) ?? NativeIntakeLimits.defaultMIMEType
    }

    /// Strictly validates a share-relative filename stored in a manifest or requested via
    /// `readShareItem`. Rejects any path separator, dot-prefix, `..`, or control/bidi scalar.
    public static func validateRelativePath(_ raw: String) throws -> String {
        guard !raw.isEmpty,
              raw.utf8.count <= NativeIntakeLimits.maxFilenameBytes,
              !raw.hasPrefix("."),
              !raw.hasSuffix("."),
              !raw.contains(".."),
              raw.trimmingCharacters(in: .whitespacesAndNewlines) == raw else {
            throw ShareIntakeError.invalidPath(raw)
        }
        for scalar in raw.unicodeScalars {
            if isForbiddenFilenameScalar(scalar) {
                throw ShareIntakeError.invalidPath(raw)
            }
        }
        return raw
    }

    /// Neutralizes an untrusted incoming `suggestedName` or source filename into a safe
    /// basename suitable for `validateRelativePath`.
    public static func sanitizeFilename(
        _ raw: String?,
        fallbackIndex: Int,
        fallbackExtension: String? = nil
    ) -> String {
        let cleanFallbackExt = sanitizeExtension(fallbackExtension)
        let index = max(1, fallbackIndex)
        var candidate = ""
        if let raw {
            let segments = raw.split(whereSeparator: { $0 == "/" || $0 == "\\" || $0 == ":" })
            if let last = segments.last {
                var filtered = String.UnicodeScalarView()
                for scalar in last.unicodeScalars where !isForbiddenFilenameScalar(scalar) {
                    filtered.append(scalar)
                }
                candidate = String(filtered)
            }
        }
        while candidate.contains("..") {
            candidate = candidate.replacingOccurrences(of: "..", with: ".")
        }
        candidate = trimDotsAndWhitespace(candidate)

        if candidate.isEmpty {
            let base = "attachment-\(index)"
            return cleanFallbackExt.map { "\(base).\($0)" } ?? base
        }

        let (rawStem, existingExt) = splitStemAndExtension(candidate)
        let ext = existingExt ?? cleanFallbackExt
        let stem = trimDotsAndWhitespace(rawStem)
        let effectiveStem = stem.isEmpty ? "attachment-\(index)" : stem
        return assembleFilename(stem: effectiveStem, suffix: "", ext: ext)
    }

    /// Returns a collision-free filename (case-insensitive) within `maxFilenameBytes`.
    public static func makeUniqueFilename(
        _ sanitized: String,
        usedLowercased: inout Set<String>
    ) -> String {
        let initialKey = sanitized.lowercased()
        if usedLowercased.insert(initialKey).inserted {
            return sanitized
        }
        let (stem, ext) = splitStemAndExtension(sanitized)
        var counter = 2
        while counter <= 10_000 {
            let candidate = assembleFilename(stem: stem, suffix: "-\(counter)", ext: ext)
            if usedLowercased.insert(candidate.lowercased()).inserted {
                return candidate
            }
            counter += 1
        }
        let fallback = "attachment-\(UUID().uuidString.lowercased().prefix(8))"
        usedLowercased.insert(fallback)
        return fallback
    }

    public static func sanitizeTitle(_ raw: String?) -> String? {
        guard let raw else { return nil }
        var scalars = String.UnicodeScalarView()
        for scalar in raw.unicodeScalars {
            if scalar.value == 0x09 || scalar.value == 0x0A || scalar.value == 0x0D {
                scalars.append(" ")
            } else if !isControlOrBidiScalar(scalar) {
                scalars.append(scalar)
            }
        }
        let trimmed = String(scalars).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let truncated = truncateUTF8(trimmed, maxBytes: NativeIntakeLimits.maxTitleBytes)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return truncated.isEmpty ? nil : truncated
    }

    public static func truncateUTF8(_ value: String, maxBytes: Int) -> String {
        guard maxBytes > 0 else { return "" }
        guard value.utf8.count > maxBytes else { return value }
        var out = ""
        var used = 0
        for ch in value {
            let len = ch.utf8.count
            if used + len > maxBytes { break }
            out.append(ch)
            used += len
        }
        return out
    }

    /// Validates a credential-free `http://` or `https://` URL and ensures its
    /// post-normalization (percent-encoded) `absoluteString` stays within `maxURLBytes`
    /// so committed share URLs always round-trip through `loadShare`.
    public static func validateShareURL(_ raw: String) -> String? {
        guard let valid = NormalizedServerURL.validateExternalURL(raw) else { return nil }
        let serialized = valid.absoluteString
        guard serialized.utf8.count <= NativeIntakeLimits.maxURLBytes else { return nil }
        return serialized
    }

    /// Extracts the first valid credential-free `http://` or `https://` URL from plain text.
    /// When the entire trimmed text is that URL, `remainingText` is `nil`.
    public static func extractURL(from text: String) -> (url: String, remainingText: String?)? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        if let direct = validateShareURL(trimmed) {
            return (direct, nil)
        }
        for token in trimmed.split(whereSeparator: { $0.isWhitespace }) {
            let lower = token.lowercased()
            guard lower.hasPrefix("http://") || lower.hasPrefix("https://") else { continue }
            var candidate = String(token)
            var openParens = 0
            var closeParens = 0
            for ch in candidate {
                if ch == "(" { openParens += 1 }
                else if ch == ")" { closeParens += 1 }
            }
            while let last = candidate.last, ".,;:!?)>]}'\"".contains(last) {
                if last == ")" {
                    if openParens >= closeParens { break }
                    closeParens -= 1
                }
                candidate.removeLast()
            }
            if let valid = validateShareURL(candidate) {
                return (valid, trimmed)
            }
        }
        return nil
    }

    static func fitsInlineTextBudget(_ text: String) -> Bool {
        guard text.utf8.count <= NativeIntakeLimits.maxInlineTextBytes else { return false }
        var encoded = ""
        JSONValue.appendEscapedString(text, to: &encoded)
        return encoded.utf8.count <= NativeIntakeLimits.maxInlineTextEncodedBytes
    }

    private static func isValidMIMEToken(_ value: String) -> Bool {
        for byte in value.utf8 {
            let ok = (byte >= 0x61 && byte <= 0x7A) // a-z
                || (byte >= 0x30 && byte <= 0x39)   // 0-9
                || byte == 0x21 || byte == 0x23 || byte == 0x24 || byte == 0x26
                || byte == 0x5E || byte == 0x5F || byte == 0x2E || byte == 0x2B || byte == 0x2D
            if !ok { return false }
        }
        return true
    }

    private static func isControlOrBidiScalar(_ scalar: Unicode.Scalar) -> Bool {
        let v = scalar.value
        return v < 0x20
            || (v >= 0x7F && v <= 0x9F)
            || v == 0x2028 || v == 0x2029
            || (v >= 0x202A && v <= 0x202E)
            || (v >= 0x2066 && v <= 0x2069)
    }

    private static func isForbiddenFilenameScalar(_ scalar: Unicode.Scalar) -> Bool {
        if isControlOrBidiScalar(scalar) { return true }
        return scalar == "/" || scalar == "\\" || scalar == ":"
    }

    private static func sanitizeExtension(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: CharacterSet(charactersIn: ". ").union(.whitespacesAndNewlines))
            .lowercased()
        guard !trimmed.isEmpty, trimmed.utf8.count <= NativeIntakeLimits.maxExtensionBytes else {
            return nil
        }
        for byte in trimmed.utf8 {
            let isAlnum = (byte >= 0x61 && byte <= 0x7A) || (byte >= 0x30 && byte <= 0x39)
            if !isAlnum { return nil }
        }
        return trimmed
    }

    private static func splitStemAndExtension(_ name: String) -> (stem: String, ext: String?) {
        guard let dot = name.lastIndex(of: "."), dot > name.startIndex else {
            return (name, nil)
        }
        let rawExt = String(name[name.index(after: dot)...])
        guard let cleanExt = sanitizeExtension(rawExt) else {
            return (name, nil)
        }
        return (String(name[..<dot]), cleanExt)
    }

    private static func trimDotsAndWhitespace(_ value: String) -> String {
        let set = CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: "."))
        return value.trimmingCharacters(in: set)
    }

    private static func assembleFilename(stem: String, suffix: String, ext: String?) -> String {
        let extPart = ext.map { ".\($0)" } ?? ""
        let reserved = suffix.utf8.count + extPart.utf8.count
        let budget = max(1, NativeIntakeLimits.maxFilenameBytes - reserved)
        var clipped = trimDotsAndWhitespace(truncateUTF8(stem, maxBytes: budget))
        if clipped.isEmpty {
            clipped = truncateUTF8("file", maxBytes: budget)
        }
        return clipped + suffix + extPart
    }
}

/// Configurable limits injected into `ShareInboxStore` (defaults to `NativeIntakeLimits`).
public struct ShareInboxQuota: Equatable, Sendable {
    public let maxItems: Int
    public let maxItemBytes: Int64
    public let maxTotalBytes: Int64

    public static let standard = ShareInboxQuota(
        maxItems: NativeIntakeLimits.maxShareItems,
        maxItemBytes: NativeIntakeLimits.maxShareItemBytes,
        maxTotalBytes: NativeIntakeLimits.maxShareTotalBytes
    )

    public init(maxItems: Int, maxItemBytes: Int64, maxTotalBytes: Int64) {
        self.maxItems = max(1, maxItems)
        self.maxItemBytes = max(0, maxItemBytes)
        self.maxTotalBytes = max(0, maxTotalBytes)
    }
}

/// POSIX/symlink-safe App Group staging store for `ImpromptuShare` ↔ host app handoff.
///
/// Layout inside `rootURL` (`<AppGroup>/Library/Application Support/ImpromptuShares/`):
/// - `share-<uuid>.json` — atomically written commit manifest
/// - `<uuid>/<path>` — staged regular files referenced by `share-<uuid>.json`
/// - `.tmp-<uuid>/` — in-flight staging directory removed on commit, cancel, error, or 24h sweep
public struct ShareInboxStore: Sendable {
    public let rootURL: URL
    public let quota: ShareInboxQuota

    public init(rootURL: URL, quota: ShareInboxQuota = .standard) {
        self.rootURL = rootURL.standardizedFileURL
        self.quota = quota
    }

    /// Resolves the shared App Group inbox directory. Unlike `AppGroupDeltaCache`, this never
    /// falls back to an app-private container because a Share Extension cannot hand off files
    /// across separate sandboxes; unsigned builds receive `.appGroupUnavailable`.
    public static func resolveAppGroupURL(
        appGroupIdentifier: String,
        containerLookup: (String) -> URL? = {
            FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: $0)
        }
    ) -> Result<URL, ShareIntakeError> {
        let trimmed = appGroupIdentifier.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              trimmed.hasPrefix("group."),
              !trimmed.contains("$("),
              let groupURL = containerLookup(trimmed) else {
            return .failure(.appGroupUnavailable(trimmed.isEmpty ? appGroupIdentifier : trimmed))
        }
        let inbox = groupURL
            .appendingPathComponent("Library", isDirectory: true)
            .appendingPathComponent("Application Support", isDirectory: true)
            .appendingPathComponent(ImpromptuConstants.shareInboxDirectoryName, isDirectory: true)
            .standardizedFileURL
        return .success(inbox)
    }

    public static func validateShareId(_ raw: String) throws -> String {
        guard Identifiers.isUUIDv4(raw), UUID(uuidString: raw) != nil else {
            throw ShareIntakeError.invalidShareId(raw)
        }
        return raw.lowercased()
    }

    public func manifestURL(for canonicalId: String) -> URL {
        rootURL.appendingPathComponent("share-\(canonicalId).json", isDirectory: false)
    }

    public func itemsDirectoryURL(for canonicalId: String) -> URL {
        rootURL.appendingPathComponent(canonicalId, isDirectory: true)
    }

    func stagingDirectoryURL(for canonicalId: String) -> URL {
        rootURL.appendingPathComponent(".tmp-\(canonicalId)", isDirectory: true)
    }

    public func beginStaging(
        id: String = UUID().uuidString.lowercased(),
        nowMs: Int64 = EpochClock.nowMs()
    ) throws -> ShareStagingSession {
        let canonicalId = try Self.validateShareId(id)
        try SharePOSIX.ensureProtectedDirectory(rootURL, excludeFromBackup: true)
        let stagingURL = stagingDirectoryURL(for: canonicalId)
        try SharePOSIX.rejectSymlink(stagingURL.path)
        if SharePOSIX.lstatInfo(stagingURL.path) != nil {
            try SharePOSIX.removeEntryWithoutFollowing(stagingURL)
        }
        try SharePOSIX.ensureProtectedDirectory(stagingURL, excludeFromBackup: false)
        return ShareStagingSession(
            store: self,
            id: canonicalId,
            createdAtMs: nowMs,
            stagingURL: stagingURL
        )
    }

    public func loadShare(id: String, nowMs: Int64 = EpochClock.nowMs()) throws -> SharePayload {
        let canonicalId = try Self.validateShareId(id)
        try SharePOSIX.rejectSymlink(rootURL.path)
        let manifest = manifestURL(for: canonicalId)
        guard SharePOSIX.lstatInfo(manifest.path) != nil else {
            throw ShareIntakeError.shareNotFound(canonicalId)
        }
        let data = try SharePOSIX.readRegularFileBounded(
            path: manifest.path,
            maxBytes: NativeIntakeLimits.maxManifestBytes
        )
        let payload: SharePayload
        do {
            payload = try JSONDecoder().decode(SharePayload.self, from: data)
        } catch {
            throw ShareIntakeError.invalidManifest("malformed JSON")
        }
        try validatePayload(payload, expectedId: canonicalId, nowMs: nowMs)
        return payload
    }

    public func listPendingShareIds(nowMs: Int64 = EpochClock.nowMs()) -> [String] {
        guard let rootInfo = SharePOSIX.lstatInfo(rootURL.path),
              (rootInfo.st_mode & S_IFMT) == S_IFDIR else {
            return []
        }
        guard let names = try? FileManager().contentsOfDirectory(atPath: rootURL.path) else {
            return []
        }
        var found: [(id: String, createdAtMs: Int64)] = []
        for name in names {
            guard let id = Self.shareIdFromManifestFilename(name),
                  let payload = try? loadShare(id: id, nowMs: nowMs) else {
                continue
            }
            found.append((id: id, createdAtMs: payload.createdAtMs))
        }
        found.sort { lhs, rhs in
            if lhs.createdAtMs != rhs.createdAtMs {
                return lhs.createdAtMs < rhs.createdAtMs
            }
            return lhs.id < rhs.id
        }
        if found.count > NativeIntakeLimits.maxPendingActions {
            found = Array(found.suffix(NativeIntakeLimits.maxPendingActions))
        }
        return found.map(\.id)
    }

    public func readShareItem(
        id: String,
        path: String,
        offset: Int64 = 0,
        length: Int = NativeIntakeLimits.defaultReadChunkBytes,
        nowMs: Int64 = EpochClock.nowMs()
    ) throws -> ShareItemChunk {
        let canonicalId = try Self.validateShareId(id)
        let safePath = try ShareSanitizer.validateRelativePath(path)
        guard offset >= 0 else {
            throw ShareIntakeError.invalidReadRange("offset must be >= 0")
        }
        guard length >= 1, length <= NativeIntakeLimits.maxReadChunkBytes else {
            throw ShareIntakeError.invalidReadRange(
                "length must be between 1 and \(NativeIntakeLimits.maxReadChunkBytes)"
            )
        }
        let payload = try loadShare(id: canonicalId, nowMs: nowMs)
        guard let item = payload.items.first(where: { $0.path == safePath }) else {
            throw ShareIntakeError.itemNotFound(safePath)
        }
        guard offset <= item.size else {
            throw ShareIntakeError.invalidReadRange("offset \(offset) exceeds item size \(item.size)")
        }

        let dirURL = itemsDirectoryURL(for: canonicalId)
        let fileURL = dirURL.appendingPathComponent(safePath, isDirectory: false)
        try SharePOSIX.verifyConfined(fileURL: fileURL, insideDirectory: dirURL)

        let (fd, st) = try SharePOSIX.openRegularFileReadOnly(path: fileURL.path)
        defer { _ = close(fd) }
        guard Int64(st.st_size) == item.size else {
            throw ShareIntakeError.invalidManifest("size mismatch for '\(safePath)'")
        }

        if offset == item.size {
            return ShareItemChunk(
                base64: "",
                offset: offset,
                bytesRead: 0,
                size: item.size,
                eof: true,
                mime: item.mime,
                name: item.name
            )
        }

        let remaining = item.size - offset
        let toRead = Int(min(Int64(length), remaining))
        var buffer = Data(count: toRead)
        var totalRead = 0
        try buffer.withUnsafeMutableBytes { rawBuf in
            guard let base = rawBuf.baseAddress else { return }
            while totalRead < toRead {
                let n = pread(fd, base.advanced(by: totalRead), toRead - totalRead, off_t(offset + Int64(totalRead)))
                if n < 0 {
                    if errno == EINTR { continue }
                    throw ShareIntakeError.classifyPOSIX(errno, context: "pread")
                }
                if n == 0 { break }
                totalRead += n
            }
        }
        if totalRead < toRead {
            buffer.removeSubrange(totalRead..<toRead)
        }
        let eof = (offset + Int64(totalRead)) >= item.size
        return ShareItemChunk(
            base64: buffer.base64EncodedString(),
            offset: offset,
            bytesRead: totalRead,
            size: item.size,
            eof: eof,
            mime: item.mime,
            name: item.name
        )
    }

    /// Idempotently removes a staged share's manifest, item directory, and any leftover staging dir.
    @discardableResult
    public func clearShare(id: String) throws -> Bool {
        let canonicalId = try Self.validateShareId(id)
        try SharePOSIX.rejectSymlink(rootURL.path)
        var deleted = false
        for url in [manifestURL(for: canonicalId), itemsDirectoryURL(for: canonicalId)] {
            if SharePOSIX.lstatInfo(url.path) != nil {
                try SharePOSIX.removeEntryWithoutFollowing(url)
                deleted = true
            }
        }
        let tmp = stagingDirectoryURL(for: canonicalId)
        if SharePOSIX.lstatInfo(tmp.path) != nil {
            try SharePOSIX.removeEntryWithoutFollowing(tmp)
        }
        return deleted
    }

    /// Removes expired/corrupt manifests, their attachment directories, and orphaned
    /// directories or temporary staging files older than `ttlSeconds` (default 24h).
    @discardableResult
    public func sweepExpired(
        now: Date = Date(),
        ttlSeconds: TimeInterval = NativeIntakeLimits.shareTTLSeconds
    ) -> Int {
        guard let rootInfo = SharePOSIX.lstatInfo(rootURL.path),
              (rootInfo.st_mode & S_IFMT) == S_IFDIR else {
            return 0
        }
        let fm = FileManager()
        guard let names = try? fm.contentsOfDirectory(atPath: rootURL.path) else {
            return 0
        }
        let effectiveTTL = max(0, ttlSeconds)
        let cutoffEpoch = now.timeIntervalSince1970 - effectiveTTL
        let cutoffMs = Int64((cutoffEpoch * 1_000.0).rounded(.towardZero))
        var removed = 0
        var freshManifestIds = Set<String>()
        var expiredManifestIds = Set<String>()

        for name in names {
            guard let id = Self.shareIdFromManifestFilename(name) else { continue }
            let url = rootURL.appendingPathComponent(name, isDirectory: false)
            guard let st = SharePOSIX.lstatInfo(url.path) else { continue }
            let mtime = SharePOSIX.modificationTimeSeconds(st)
            var shouldRemove = (st.st_mode & S_IFMT) != S_IFREG || mtime < cutoffEpoch
            if !shouldRemove {
                do {
                    let data = try SharePOSIX.readRegularFileBounded(
                        path: url.path,
                        maxBytes: NativeIntakeLimits.maxManifestBytes
                    )
                    if let payload = try? JSONDecoder().decode(SharePayload.self, from: data),
                       payload.v == NativeIntakeLimits.manifestVersion,
                       payload.id == id {
                        if payload.createdAtMs < cutoffMs {
                            shouldRemove = true
                        }
                    } else {
                        shouldRemove = true
                    }
                } catch ShareIntakeError.lockedBeforeFirstUnlock {
                    // Preserve fresh manifests that cannot be read before first unlock
                    // (iOS still permits unlink() on protected files).
                } catch {
                    shouldRemove = true
                }
            }
            if shouldRemove {
                if (try? SharePOSIX.removeEntryWithoutFollowing(url)) != nil {
                    removed += 1
                }
                expiredManifestIds.insert(id)
            } else {
                freshManifestIds.insert(id)
            }
        }

        for name in names {
            if Self.shareIdFromManifestFilename(name) != nil { continue }
            let url = rootURL.appendingPathComponent(name, isDirectory: false)
            guard let st = SharePOSIX.lstatInfo(url.path) else { continue }
            if let id = try? Self.validateShareId(name), id == name {
                if freshManifestIds.contains(id) {
                    continue
                }
                if expiredManifestIds.contains(id) || SharePOSIX.modificationTimeSeconds(st) < cutoffEpoch {
                    if (try? SharePOSIX.removeEntryWithoutFollowing(url)) != nil {
                        removed += 1
                    }
                }
                continue
            }
            if SharePOSIX.modificationTimeSeconds(st) < cutoffEpoch {
                if (try? SharePOSIX.removeEntryWithoutFollowing(url)) != nil {
                    removed += 1
                }
            }
        }
        return removed
    }

    private func validatePayload(_ payload: SharePayload, expectedId: String, nowMs: Int64) throws {
        guard payload.v == NativeIntakeLimits.manifestVersion else {
            throw ShareIntakeError.invalidManifest("unsupported version \(payload.v)")
        }
        guard payload.id == expectedId else {
            throw ShareIntakeError.invalidManifest("id mismatch")
        }
        guard payload.createdAtMs > 0 else {
            throw ShareIntakeError.invalidManifest("invalid createdAtMs")
        }
        if nowMs > payload.createdAtMs, (nowMs - payload.createdAtMs) > NativeIntakeLimits.shareTTLMs {
            throw ShareIntakeError.shareNotFound(expectedId)
        }
        if let title = payload.title, title.utf8.count > NativeIntakeLimits.maxTitleBytes {
            throw ShareIntakeError.invalidManifest("title exceeds \(NativeIntakeLimits.maxTitleBytes) bytes")
        }
        if let text = payload.text, !ShareSanitizer.fitsInlineTextBudget(text) {
            throw ShareIntakeError.invalidManifest("inline text exceeds budget")
        }
        if let url = payload.url, ShareSanitizer.validateShareURL(url) == nil {
            throw ShareIntakeError.invalidManifest("invalid url")
        }
        guard payload.items.count <= quota.maxItems else {
            throw ShareIntakeError.tooManyItems(max: quota.maxItems)
        }

        var seenPaths = Set<String>()
        var totalBytes: Int64 = 0
        for item in payload.items {
            _ = try ShareSanitizer.validateRelativePath(item.path)
            _ = try ShareSanitizer.validateRelativePath(item.name)
            let normalizedMIME = try ShareSanitizer.validateMIME(item.mime)
            guard normalizedMIME == item.mime else {
                throw ShareIntakeError.invalidMIME(item.mime)
            }
            guard seenPaths.insert(item.path.lowercased()).inserted else {
                throw ShareIntakeError.invalidManifest("duplicate item path '\(item.path)'")
            }
            guard item.size >= 0 else {
                throw ShareIntakeError.invalidManifest("negative item size")
            }
            guard item.size <= quota.maxItemBytes else {
                throw ShareIntakeError.itemTooLarge(maxBytes: quota.maxItemBytes)
            }
            let (nextTotal, overflow) = totalBytes.addingReportingOverflow(item.size)
            guard !overflow, nextTotal <= quota.maxTotalBytes else {
                throw ShareIntakeError.totalTooLarge(maxBytes: quota.maxTotalBytes)
            }
            totalBytes = nextTotal
        }

        let hasText = !(payload.text?.isEmpty ?? true)
        let hasURL = !(payload.url?.isEmpty ?? true)
        guard hasText || hasURL || !payload.items.isEmpty else {
            throw ShareIntakeError.emptyShare
        }

        if !payload.items.isEmpty {
            let dirURL = itemsDirectoryURL(for: expectedId)
            guard let dirInfo = SharePOSIX.lstatInfo(dirURL.path) else {
                throw ShareIntakeError.invalidManifest("missing items directory")
            }
            if (dirInfo.st_mode & S_IFMT) == S_IFLNK {
                throw ShareIntakeError.symlinkRejected
            }
            guard (dirInfo.st_mode & S_IFMT) == S_IFDIR else {
                throw ShareIntakeError.invalidManifest("items path is not a directory")
            }
            for item in payload.items {
                let fileURL = dirURL.appendingPathComponent(item.path, isDirectory: false)
                guard let st = SharePOSIX.lstatInfo(fileURL.path) else {
                    throw ShareIntakeError.itemNotFound(item.path)
                }
                if (st.st_mode & S_IFMT) == S_IFLNK {
                    throw ShareIntakeError.symlinkRejected
                }
                guard (st.st_mode & S_IFMT) == S_IFREG else {
                    throw ShareIntakeError.notRegularFile
                }
                guard Int64(st.st_size) == item.size else {
                    throw ShareIntakeError.invalidManifest("size mismatch for '\(item.path)'")
                }
            }
        }

        do {
            try payload.toActionJSONValue().validate(
                maxBytes: NativeIntakeLimits.maxActionPayloadBytes,
                rejectTier1Keys: true
            )
        } catch {
            throw ShareIntakeError.invalidManifest("action payload exceeds envelope bounds")
        }
    }

    private static func shareIdFromManifestFilename(_ name: String) -> String? {
        let prefix = "share-"
        let suffix = ".json"
        guard name.hasPrefix(prefix), name.hasSuffix(suffix) else { return nil }
        let core = String(name.dropFirst(prefix.count).dropLast(suffix.count))
        guard let canonical = try? validateShareId(core), canonical == core else { return nil }
        return canonical
    }
}

/// Thread-safe, cancellable staging transaction for a single outgoing `ImpromptuShare` payload.
/// Automatically removes its `.tmp-<id>/` directory on `cancel()`, failed `commit()`, or `deinit`.
public final class ShareStagingSession: @unchecked Sendable {
    public let id: String
    public let createdAtMs: Int64

    private let store: ShareInboxStore
    private let stagingURL: URL
    private let lock = NSLock()

    private var title: String?
    private var url: String?
    private var textParts: [String] = []
    private var items: [SharedItem] = []
    private var usedFilenames = Set<String>()
    private var totalBytes: Int64 = 0
    private var activeCopies = 0
    private var reservedSlots = 0
    private var reservedBytes: Int64 = 0
    private var isCancelled = false
    private var isCommitted = false

    fileprivate init(store: ShareInboxStore, id: String, createdAtMs: Int64, stagingURL: URL) {
        self.store = store
        self.id = id
        self.createdAtMs = createdAtMs
        self.stagingURL = stagingURL
    }

    deinit {
        if !isCommitted {
            try? SharePOSIX.removeEntryWithoutFollowing(stagingURL)
        }
    }

    public func setTitleIfAbsent(_ raw: String?) {
        guard let clean = ShareSanitizer.sanitizeTitle(raw) else { return }
        lock.lock()
        defer { lock.unlock() }
        if title == nil, !isCancelled, !isCommitted {
            title = clean
        }
    }

    @discardableResult
    public func setURLIfAbsent(_ raw: String?) -> Bool {
        guard let raw, let valid = ShareSanitizer.validateShareURL(raw) else {
            return false
        }
        lock.lock()
        defer { lock.unlock() }
        guard !isCancelled, !isCommitted, url == nil else { return false }
        url = valid
        return true
    }

    @discardableResult
    public func appendText(_ raw: String) throws -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        if !ShareSanitizer.fitsInlineTextBudget(trimmed) {
            _ = try stageData(
                Data(trimmed.utf8),
                suggestedName: NativeIntakeLimits.overflowTextFilename,
                mimeType: "text/plain",
                fallbackExtension: "txt"
            )
            return true
        }
        let overflowData: Data? = try {
            lock.lock()
            defer { lock.unlock() }
            try ensureOpenLocked()
            if textParts.contains(trimmed) { return nil }
            let combined = (textParts + [trimmed]).joined(separator: "\n\n")
            if ShareSanitizer.fitsInlineTextBudget(combined) {
                textParts.append(trimmed)
                return nil
            }
            return Data(trimmed.utf8)
        }()
        if let overflowData {
            _ = try stageData(
                overflowData,
                suggestedName: NativeIntakeLimits.overflowTextFilename,
                mimeType: "text/plain",
                fallbackExtension: "txt"
            )
        }
        return true
    }

    /// Streams a regular file into `.tmp-<id>/` in 64 KiB chunks without loading it into RAM.
    /// Rejects symlinks, directories, FIFOs, and files exceeding per-item or total byte caps.
    @discardableResult
    public func stageFile(
        from sourceURL: URL,
        suggestedName: String?,
        mimeType: String?,
        fallbackExtension: String? = nil
    ) throws -> SharedItem {
        guard sourceURL.isFileURL else {
            throw ShareIntakeError.notRegularFile
        }
        let (srcFD, srcStat) = try SharePOSIX.openRegularFileReadOnly(path: sourceURL.path)
        defer { _ = close(srcFD) }

        let declaredSize = Int64(srcStat.st_size)
        guard declaredSize >= 0, declaredSize <= store.quota.maxItemBytes else {
            throw ShareIntakeError.itemTooLarge(maxBytes: store.quota.maxItemBytes)
        }

        let mime = ShareSanitizer.sanitizeIncomingMIME(mimeType)
        let reservation = try reserveSlot(
            suggestedName: suggestedName ?? sourceURL.lastPathComponent,
            fallbackExtension: fallbackExtension ?? (sourceURL.pathExtension.isEmpty ? nil : sourceURL.pathExtension),
            initialBytes: declaredSize
        )
        let dstURL = stagingURL.appendingPathComponent(reservation.path, isDirectory: false)
        var written: Int64 = 0
        var reserved = declaredSize
        do {
            let dstFD = try SharePOSIX.openNewFileWriteOnly(path: dstURL.path)
            var dstOpen = true
            defer {
                if dstOpen { _ = close(dstFD) }
            }

            var chunk = [UInt8](repeating: 0, count: NativeIntakeLimits.copyChunkBytes)
            while true {
                if isCancelledOrTaskCancelled() {
                    throw ShareIntakeError.cancelled
                }
                let n = chunk.withUnsafeMutableBytes { buf -> Int in
                    guard let base = buf.baseAddress else { return 0 }
                    return read(srcFD, base, buf.count)
                }
                if n < 0 {
                    if errno == EINTR { continue }
                    throw ShareIntakeError.classifyPOSIX(errno, context: "read")
                }
                if n == 0 { break }

                let (nextWritten, overflow) = written.addingReportingOverflow(Int64(n))
                guard !overflow, nextWritten <= store.quota.maxItemBytes else {
                    throw ShareIntakeError.itemTooLarge(maxBytes: store.quota.maxItemBytes)
                }
                if nextWritten > reserved {
                    let delta = nextWritten - reserved
                    try growReservation(by: delta)
                    reserved = nextWritten
                }

                try chunk.withUnsafeBytes { buf in
                    guard let base = buf.baseAddress else { return }
                    try SharePOSIX.writeAll(fd: dstFD, base: base, count: n)
                }
                written = nextWritten
            }

            if close(dstFD) != 0 {
                dstOpen = false
                throw ShareIntakeError.classifyPOSIX(errno, context: "close")
            }
            dstOpen = false
            SharePOSIX.applyFileProtection(dstURL.path)

            let item = SharedItem(mime: mime, name: reservation.name, size: written, path: reservation.path)
            try finishReservation(item: item, reservedBytes: reserved, dstURL: dstURL)
            return item
        } catch {
            _ = unlink(dstURL.path)
            abortReservation(path: reservation.path, reservedBytes: reserved)
            throw ShareIntakeError.classify(error)
        }
    }

    /// Writes already-buffered bytes (such as overflow plain text) into `.tmp-<id>/`.
    @discardableResult
    public func stageData(
        _ data: Data,
        suggestedName: String?,
        mimeType: String?,
        fallbackExtension: String? = nil
    ) throws -> SharedItem {
        let size = Int64(data.count)
        guard size <= store.quota.maxItemBytes else {
            throw ShareIntakeError.itemTooLarge(maxBytes: store.quota.maxItemBytes)
        }
        let mime = ShareSanitizer.sanitizeIncomingMIME(mimeType)
        let reservation = try reserveSlot(
            suggestedName: suggestedName,
            fallbackExtension: fallbackExtension,
            initialBytes: size
        )
        let dstURL = stagingURL.appendingPathComponent(reservation.path, isDirectory: false)
        do {
            if isCancelledOrTaskCancelled() {
                throw ShareIntakeError.cancelled
            }
            let dstFD = try SharePOSIX.openNewFileWriteOnly(path: dstURL.path)
            var dstOpen = true
            defer {
                if dstOpen { _ = close(dstFD) }
            }
            if !data.isEmpty {
                try data.withUnsafeBytes { buf in
                    guard let base = buf.baseAddress else { return }
                    try SharePOSIX.writeAll(fd: dstFD, base: base, count: data.count)
                }
            }
            if close(dstFD) != 0 {
                dstOpen = false
                throw ShareIntakeError.classifyPOSIX(errno, context: "close")
            }
            dstOpen = false
            SharePOSIX.applyFileProtection(dstURL.path)
            let item = SharedItem(mime: mime, name: reservation.name, size: size, path: reservation.path)
            try finishReservation(item: item, reservedBytes: size, dstURL: dstURL)
            return item
        } catch {
            _ = unlink(dstURL.path)
            abortReservation(path: reservation.path, reservedBytes: size)
            throw ShareIntakeError.classify(error)
        }
    }

    public func commit() throws -> SharePayload {
        lock.lock()
        if isCancelled || Task.isCancelled {
            isCancelled = true
            let shouldClean = activeCopies == 0
            lock.unlock()
            if shouldClean {
                try? SharePOSIX.removeEntryWithoutFollowing(stagingURL)
            }
            throw ShareIntakeError.cancelled
        }
        guard !isCommitted else {
            lock.unlock()
            throw ShareIntakeError.ioFailure("staging session already committed")
        }
        guard activeCopies == 0 else {
            lock.unlock()
            throw ShareIntakeError.ioFailure("cannot commit while an attachment copy is active")
        }
        let snapshotTitle = title
        var snapshotURL = url
        let joinedText = textParts.joined(separator: "\n\n").trimmingCharacters(in: .whitespacesAndNewlines)
        var snapshotText: String? = joinedText.isEmpty ? nil : joinedText
        let snapshotItems = items
        isCommitted = true
        lock.unlock()

        if snapshotURL == nil, let text = snapshotText, let extracted = ShareSanitizer.extractURL(from: text) {
            snapshotURL = extracted.url
            snapshotText = extracted.remainingText
        }
        if let currentURL = snapshotURL, snapshotText == currentURL {
            snapshotText = nil
        }

        let payload = SharePayload(
            id: id,
            createdAtMs: createdAtMs,
            text: snapshotText,
            url: snapshotURL,
            title: snapshotTitle,
            items: snapshotItems
        )

        let itemsDir = store.itemsDirectoryURL(for: id)
        let manifest = store.manifestURL(for: id)
        var movedItemsDir = false
        do {
            guard snapshotText != nil || snapshotURL != nil || !snapshotItems.isEmpty else {
                throw ShareIntakeError.emptyShare
            }
            try payload.toActionJSONValue().validate(
                maxBytes: NativeIntakeLimits.maxActionPayloadBytes,
                rejectTier1Keys: true
            )
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys]
            let manifestData = try encoder.encode(payload)
            guard manifestData.count <= NativeIntakeLimits.maxManifestBytes else {
                throw ShareIntakeError.invalidManifest("manifest exceeds \(NativeIntakeLimits.maxManifestBytes) bytes")
            }

            let fm = FileManager()
            if !snapshotItems.isEmpty {
                try SharePOSIX.rejectSymlink(itemsDir.path)
                if SharePOSIX.lstatInfo(itemsDir.path) != nil {
                    try SharePOSIX.removeEntryWithoutFollowing(itemsDir)
                }
                try fm.moveItem(at: stagingURL, to: itemsDir)
                movedItemsDir = true
            } else {
                try? SharePOSIX.removeEntryWithoutFollowing(stagingURL)
            }
            try SharePOSIX.atomicWrite(manifestData, to: manifest)
            return payload
        } catch {
            if movedItemsDir {
                try? SharePOSIX.removeEntryWithoutFollowing(itemsDir)
            }
            try? SharePOSIX.removeEntryWithoutFollowing(stagingURL)
            throw ShareIntakeError.classify(error)
        }
    }

    public func cancel() {
        lock.lock()
        guard !isCommitted else {
            lock.unlock()
            return
        }
        isCancelled = true
        let shouldClean = activeCopies == 0
        lock.unlock()
        if shouldClean {
            try? SharePOSIX.removeEntryWithoutFollowing(stagingURL)
        }
    }

    private func ensureOpenLocked() throws {
        if isCancelled || Task.isCancelled {
            throw ShareIntakeError.cancelled
        }
        if isCommitted {
            throw ShareIntakeError.ioFailure("staging session already committed")
        }
    }

    private func isCancelledOrTaskCancelled() -> Bool {
        if Task.isCancelled { return true }
        lock.lock()
        defer { lock.unlock() }
        return isCancelled
    }

    private func reserveSlot(
        suggestedName: String?,
        fallbackExtension: String?,
        initialBytes: Int64
    ) throws -> (name: String, path: String) {
        lock.lock()
        defer { lock.unlock() }
        try ensureOpenLocked()
        let nextIndex = items.count + reservedSlots + 1
        guard nextIndex <= store.quota.maxItems else {
            throw ShareIntakeError.tooManyItems(max: store.quota.maxItems)
        }
        let (used, o1) = totalBytes.addingReportingOverflow(reservedBytes)
        let (projected, o2) = used.addingReportingOverflow(initialBytes)
        guard !o1, !o2, projected <= store.quota.maxTotalBytes else {
            throw ShareIntakeError.totalTooLarge(maxBytes: store.quota.maxTotalBytes)
        }
        let displayName = ShareSanitizer.sanitizeFilename(
            suggestedName,
            fallbackIndex: nextIndex,
            fallbackExtension: fallbackExtension
        )
        let uniquePath = ShareSanitizer.makeUniqueFilename(displayName, usedLowercased: &usedFilenames)
        reservedSlots += 1
        reservedBytes += initialBytes
        activeCopies += 1
        return (name: displayName, path: uniquePath)
    }

    private func growReservation(by delta: Int64) throws {
        lock.lock()
        defer { lock.unlock() }
        try ensureOpenLocked()
        let (used, o1) = totalBytes.addingReportingOverflow(reservedBytes)
        let (projected, o2) = used.addingReportingOverflow(delta)
        guard !o1, !o2, projected <= store.quota.maxTotalBytes else {
            throw ShareIntakeError.totalTooLarge(maxBytes: store.quota.maxTotalBytes)
        }
        reservedBytes += delta
    }

    private func finishReservation(item: SharedItem, reservedBytes amount: Int64, dstURL: URL) throws {
        lock.lock()
        if isCancelled || isCommitted {
            lock.unlock()
            _ = unlink(dstURL.path)
            throw ShareIntakeError.cancelled
        }
        reservedSlots -= 1
        reservedBytes -= amount
        activeCopies -= 1
        totalBytes += item.size
        items.append(item)
        lock.unlock()
    }

    private func abortReservation(path: String, reservedBytes amount: Int64) {
        lock.lock()
        reservedSlots -= 1
        reservedBytes -= amount
        activeCopies -= 1
        usedFilenames.remove(path.lowercased())
        let shouldClean = isCancelled && activeCopies == 0 && !isCommitted
        lock.unlock()
        if shouldClean {
            try? SharePOSIX.removeEntryWithoutFollowing(stagingURL)
        }
    }
}

private enum SharePOSIX {
    static func lstatInfo(_ path: String) -> stat? {
        var st = stat()
        guard lstat(path, &st) == 0 else { return nil }
        return st
    }

    static func modificationTimeSeconds(_ st: stat) -> TimeInterval {
        #if canImport(Darwin)
        return TimeInterval(st.st_mtimespec.tv_sec) + TimeInterval(st.st_mtimespec.tv_nsec) / 1_000_000_000
        #else
        return TimeInterval(st.st_mtim.tv_sec) + TimeInterval(st.st_mtim.tv_nsec) / 1_000_000_000
        #endif
    }

    static func rejectSymlink(_ path: String) throws {
        if let st = lstatInfo(path), (st.st_mode & S_IFMT) == S_IFLNK {
            throw ShareIntakeError.symlinkRejected
        }
    }

    static func verifyConfined(fileURL: URL, insideDirectory dirURL: URL) throws {
        let resolvedDir = dirURL.resolvingSymlinksInPath().standardizedFileURL.path
        let resolvedFile = fileURL.resolvingSymlinksInPath().standardizedFileURL.path
        let prefix = resolvedDir.hasSuffix("/") ? resolvedDir : resolvedDir + "/"
        guard resolvedFile.hasPrefix(prefix) else {
            throw ShareIntakeError.invalidPath(fileURL.lastPathComponent)
        }
    }

    static func ensureProtectedDirectory(_ url: URL, excludeFromBackup: Bool) throws {
        try rejectSymlink(url.path)
        var attrs: [FileAttributeKey: Any]?
        #if os(iOS)
        attrs = [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        #endif
        do {
            try FileManager().createDirectory(at: url, withIntermediateDirectories: true, attributes: attrs)
        } catch {
            throw ShareIntakeError.classify(error)
        }
        try rejectSymlink(url.path)
        if excludeFromBackup {
            var mutable = url
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try? mutable.setResourceValues(values)
        }
    }

    static func applyFileProtection(_ path: String) {
        #if os(iOS)
        try? FileManager().setAttributes(
            [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication],
            ofItemAtPath: path
        )
        #else
        _ = path
        #endif
    }

    static func openRegularFileReadOnly(path: String) throws -> (Int32, stat) {
        let fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
        if fd < 0 {
            throw ShareIntakeError.classifyPOSIX(errno, context: "open")
        }
        var st = stat()
        if fstat(fd, &st) != 0 {
            let err = errno
            _ = close(fd)
            throw ShareIntakeError.classifyPOSIX(err, context: "fstat")
        }
        guard (st.st_mode & S_IFMT) == S_IFREG else {
            _ = close(fd)
            throw ShareIntakeError.notRegularFile
        }
        // Clear O_NONBLOCK once S_IFREG is confirmed so dataless/File Provider files do not return EAGAIN.
        let flags = fcntl(fd, F_GETFL)
        if flags >= 0, (flags & O_NONBLOCK) != 0 {
            _ = fcntl(fd, F_SETFL, flags & ~O_NONBLOCK)
        }
        return (fd, st)
    }

    static func openNewFileWriteOnly(path: String) throws -> Int32 {
        let fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, mode_t(0o600))
        if fd < 0 {
            throw ShareIntakeError.classifyPOSIX(errno, context: "create")
        }
        return fd
    }

    static func writeAll(fd: Int32, base: UnsafeRawPointer, count: Int) throws {
        var offset = 0
        while offset < count {
            let n = write(fd, base.advanced(by: offset), count - offset)
            if n < 0 {
                if errno == EINTR { continue }
                throw ShareIntakeError.classifyPOSIX(errno, context: "write")
            }
            if n == 0 {
                throw ShareIntakeError.ioFailure("short write")
            }
            offset += n
        }
    }

    static func readRegularFileBounded(path: String, maxBytes: Int) throws -> Data {
        let (fd, st) = try openRegularFileReadOnly(path: path)
        defer { _ = close(fd) }
        guard st.st_size >= 0, st.st_size <= off_t(maxBytes) else {
            throw ShareIntakeError.invalidManifest("manifest exceeds \(maxBytes) bytes")
        }
        var out = Data()
        out.reserveCapacity(Int(st.st_size))
        var chunk = [UInt8](repeating: 0, count: min(maxBytes + 1, 16 * 1024))
        while true {
            let n = chunk.withUnsafeMutableBytes { buf -> Int in
                guard let base = buf.baseAddress else { return 0 }
                return read(fd, base, buf.count)
            }
            if n < 0 {
                if errno == EINTR { continue }
                throw ShareIntakeError.classifyPOSIX(errno, context: "read")
            }
            if n == 0 { break }
            guard out.count + n <= maxBytes else {
                throw ShareIntakeError.invalidManifest("manifest exceeds \(maxBytes) bytes")
            }
            out.append(contentsOf: chunk[0..<n])
        }
        return out
    }

    static func atomicWrite(_ data: Data, to url: URL) throws {
        let parent = url.deletingLastPathComponent()
        try rejectSymlink(parent.path)
        try rejectSymlink(url.path)
        let tmp = parent.appendingPathComponent(".\(url.lastPathComponent).\(UUID().uuidString.lowercased()).tmp")
        var options: Data.WritingOptions = []
        #if os(iOS)
        options.insert(.completeFileProtectionUntilFirstUserAuthentication)
        #endif
        let fm = FileManager()
        do {
            try data.write(to: tmp, options: options)
            if lstatInfo(url.path) != nil {
                _ = try fm.replaceItemAt(url, withItemAt: tmp)
            } else {
                try fm.moveItem(at: tmp, to: url)
            }
        } catch {
            try? removeEntryWithoutFollowing(tmp)
            throw ShareIntakeError.classify(error)
        }
    }

    static func removeEntryWithoutFollowing(_ url: URL) throws {
        guard let st = lstatInfo(url.path) else { return }
        if (st.st_mode & S_IFMT) == S_IFLNK || (st.st_mode & S_IFMT) != S_IFDIR {
            if unlink(url.path) != 0, errno != ENOENT {
                throw ShareIntakeError.classifyPOSIX(errno, context: "unlink")
            }
            return
        }
        do {
            try FileManager().removeItem(at: url)
        } catch {
            let ns = error as NSError
            if ns.domain == NSCocoaErrorDomain && ns.code == NSFileNoSuchFileError {
                return
            }
            throw ShareIntakeError.classify(error)
        }
    }
}

// MARK: - Buffered Native Action Queue & Per-Surface Share Authorization

/// Logical WebView surface hosting `ImpNativeIntake`.
public enum NativeIntakeSurface: Hashable, Sendable {
    case zoneA
    case zoneB(pairingId: String)
    case demo

    public static func normalizedZoneB(_ pairingId: String) -> NativeIntakeSurface {
        .zoneB(pairingId: pairingId.lowercased())
    }
}

/// Identifies a specific document load generation of a `NativeIntakeSurface`.
public struct NativeIntakeSurfaceToken: Hashable, Sendable {
    public let surface: NativeIntakeSurface
    public let generation: UInt64

    public init(surface: NativeIntakeSurface, generation: UInt64) {
        self.surface = surface
        self.generation = generation
    }
}

public struct QueuedNativeAction: Equatable, Sendable {
    public let seq: UInt64
    public let action: NativeAction

    public init(seq: UInt64, action: NativeAction) {
        self.seq = seq
        self.action = action
    }
}

/// Generation-scoped readiness state for a Zone B WebView slot so unrevealed or
/// failed cached-shell boots and stale async load completions cannot arm intake.
public struct NativeIntakeSlotState: Equatable, Sendable {
    public private(set) var generation: UInt64 = 0
    public private(set) var isReady = false
    private var canArm = false

    public init() {}

    public mutating func beginOnlineLoad() {
        generation &+= 1
        isReady = false
        canArm = true
    }

    public mutating func beginCachedShellBoot() {
        generation &+= 1
        isReady = false
        canArm = false
    }

    public mutating func markCachedShellRevealed() {
        isReady = true
        canArm = true
    }

    /// Arms readiness from a page `ready()`/`drainPending()` call or an online
    /// `didFinish` completion, rejecting stale generations and unrevealed/failed boots.
    @discardableResult
    public mutating func markReady(forGeneration expectedGeneration: UInt64) -> Bool {
        guard canArm, generation == expectedGeneration else { return false }
        isReady = true
        return true
    }

    /// Invalidates readiness on cached-shell fallback, cancelled offline boot,
    /// WebContent termination, or teardown so late messages cannot re-arm the slot.
    public mutating func invalidate() {
        generation &+= 1
        isReady = false
        canArm = false
    }
}

/// Pure, bounded native-action queue guaranteeing:
/// - zero dropped cold-start actions before WebView hydration,
/// - zero duplicate deliveries per document load (and deduped `share.id` ingestion),
/// - seamless Zone A → active Zone B/Demo handoff for unconsumed actions, and
/// - per-surface share-ID authorization so an isolated Zone B/Demo WebView can only
///   read or clear shares explicitly dispatched or drained to that surface.
public struct NativeActionQueue: Sendable {
    public enum DispatchOutcome: Equatable, Sendable {
        case delivered(consumed: Bool)
        case failed
    }

    private enum EntryState: Equatable, Sendable {
        case queued
        case inFlight(NativeIntakeSurfaceToken)
        case deliveredToZoneA(generation: UInt64)
    }

    private struct Entry: Equatable, Sendable {
        let seq: UInt64
        let action: NativeAction
        var state: EntryState
    }

    private struct BoundedIdSet: Sendable {
        var order: [String] = []
        var set = Set<String>()

        mutating func insert(_ id: String, limit: Int) {
            guard set.insert(id).inserted else { return }
            order.append(id)
            while order.count > limit {
                set.remove(order.removeFirst())
            }
        }
    }

    private let maxPending: Int
    private let maxSeenShares: Int
    private var nextSeq: UInt64 = 1
    private var entries: [Entry] = []
    private var seenShareOrder: [String] = []
    private var seenShareSet = Set<String>()
    private var authorizedShares: [NativeIntakeSurface: Set<String>] = [:]
    private var clearedShares: [NativeIntakeSurface: BoundedIdSet] = [:]

    public init(
        maxPending: Int = NativeIntakeLimits.maxPendingActions,
        maxSeenShares: Int = NativeIntakeLimits.maxSeenShareIds
    ) {
        self.maxPending = max(1, maxPending)
        self.maxSeenShares = max(1, maxSeenShares)
    }

    public var count: Int { entries.count }

    public func hasSeenShare(id: String) -> Bool {
        seenShareSet.contains(id.lowercased())
    }

    /// Enqueues an action, returning its monotonic sequence number, or `nil` if the
    /// share ID was already seen in this session.
    @discardableResult
    public mutating func enqueue(_ action: NativeAction) -> UInt64? {
        if let shareId = action.shareId?.lowercased() {
            guard seenShareSet.insert(shareId).inserted else {
                return nil
            }
            seenShareOrder.append(shareId)
            while seenShareOrder.count > maxSeenShares {
                let evicted = seenShareOrder.removeFirst()
                seenShareSet.remove(evicted)
            }
        }
        while entries.count >= maxPending {
            entries.removeFirst()
        }
        let seq = nextSeq
        nextSeq &+= 1
        entries.append(Entry(seq: seq, action: action, state: .queued))
        return seq
    }

    /// Returns entries currently parked in Zone A's `window.__impPendingNativeActions`
    /// that have not yet been acknowledged/consumed, for handoff when Zone B/Demo opens.
    public func zoneAHandoffCandidates() -> [(seq: UInt64, generation: UInt64)] {
        entries.compactMap { entry in
            if case let .deliveredToZoneA(gen) = entry.state {
                return (seq: entry.seq, generation: gen)
            }
            return nil
        }
    }

    public mutating func resolveZoneAHandoff(reclaimedSeqs: Set<UInt64>, consumedSeqs: Set<UInt64>) {
        entries.removeAll { entry in
            if case .deliveredToZoneA = entry.state {
                return consumedSeqs.contains(entry.seq)
            }
            return false
        }
        for idx in entries.indices {
            if case .deliveredToZoneA = entries[idx].state,
               reclaimedSeqs.contains(entries[idx].seq) {
                entries[idx].state = .queued
            }
        }
    }

    /// Re-queues unconsumed Zone A entries after a Zone A reload or WebContent termination.
    public mutating func markZoneAReset() {
        for idx in entries.indices {
            if case .deliveredToZoneA = entries[idx].state {
                entries[idx].state = .queued
            }
        }
    }

    /// Claims queued actions ready to dispatch to `token` and marks them in-flight.
    public mutating func beginDispatch(to token: NativeIntakeSurfaceToken) -> [QueuedNativeAction] {
        var batch: [QueuedNativeAction] = []
        for idx in entries.indices {
            let eligible: Bool
            switch entries[idx].state {
            case .queued:
                eligible = true
            case let .deliveredToZoneA(gen):
                eligible = token.surface == .zoneA && gen != token.generation
            case .inFlight:
                eligible = false
            }
            guard eligible else { continue }
            entries[idx].state = .inFlight(token)
            if let shareId = entries[idx].action.shareId {
                authorize(shareId: shareId, for: token.surface)
            }
            batch.append(QueuedNativeAction(seq: entries[idx].seq, action: entries[idx].action))
        }
        return batch
    }

    public mutating func completeDispatch(
        seq: UInt64,
        to token: NativeIntakeSurfaceToken,
        outcome: DispatchOutcome
    ) {
        guard let idx = entries.firstIndex(where: { $0.seq == seq }),
              entries[idx].state == .inFlight(token) else {
            return
        }
        switch outcome {
        case .failed:
            if let shareId = entries[idx].action.shareId, token.surface != .zoneA {
                authorizedShares[token.surface]?.remove(shareId.lowercased())
            }
            entries[idx].state = .queued
        case .delivered(consumed: true):
            entries.remove(at: idx)
        case .delivered(consumed: false):
            if token.surface == .zoneA {
                entries[idx].state = .deliveredToZoneA(generation: token.generation)
            } else {
                entries.remove(at: idx)
            }
        }
    }

    /// Acknowledges actions already delivered to `token` (for Zone A, without returning
    /// them again since JS splices `window.__impPendingNativeActions`) and removes +
    /// returns any remaining undelivered queued actions.
    public mutating func drainPending(for token: NativeIntakeSurfaceToken) -> [QueuedNativeAction] {
        var drained: [QueuedNativeAction] = []
        var kept: [Entry] = []
        for entry in entries {
            switch entry.state {
            case .queued:
                if let shareId = entry.action.shareId {
                    authorize(shareId: shareId, for: token.surface)
                }
                drained.append(QueuedNativeAction(seq: entry.seq, action: entry.action))
            case let .deliveredToZoneA(gen):
                if token.surface == .zoneA {
                    if gen != token.generation {
                        drained.append(QueuedNativeAction(seq: entry.seq, action: entry.action))
                    }
                } else {
                    kept.append(entry)
                }
            case .inFlight:
                kept.append(entry)
            }
        }
        entries = kept
        return drained
    }

    public mutating func markShareCleared(id: String) {
        let canonical = id.lowercased()
        entries.removeAll { $0.action.shareId?.lowercased() == canonical }
        for key in Array(authorizedShares.keys) {
            if authorizedShares[key]?.remove(canonical) != nil {
                var cleared = clearedShares[key] ?? BoundedIdSet()
                cleared.insert(canonical, limit: maxSeenShares)
                clearedShares[key] = cleared
            }
            if authorizedShares[key]?.isEmpty == true {
                authorizedShares.removeValue(forKey: key)
            }
        }
    }

    public mutating func revokeSurface(_ surface: NativeIntakeSurface) {
        authorizedShares.removeValue(forKey: surface)
        clearedShares.removeValue(forKey: surface)
    }

    public func isShareAuthorized(id: String, for surface: NativeIntakeSurface) -> Bool {
        if surface == .zoneA { return true }
        return authorizedShares[surface]?.contains(id.lowercased()) == true
    }

    /// True when `surface` was previously authorized for `id` and `id` has since been
    /// cleared (and the surface has not been revoked), enabling idempotent `clearShare` retries.
    public func wasShareCleared(id: String, for surface: NativeIntakeSurface) -> Bool {
        guard surface != .zoneA else { return false }
        return clearedShares[surface]?.set.contains(id.lowercased()) == true
    }

    private mutating func authorize(shareId: String, for surface: NativeIntakeSurface) {
        guard surface != .zoneA else { return }
        authorizedShares[surface, default: []].insert(shareId.lowercased())
    }
}

// MARK: - ImpNativeIntake Bridge Envelope, Gate & Scripts

/// Typed inbound operations for `window.ImpNativeIntake` (`{ v: 1, id, op, args }`).
public enum NativeIntakeRequest: Equatable, Sendable {
    case ready
    case drainPending
    case readShareItem(id: String, path: String, offset: Int64, length: Int)
    case clearShare(id: String)
    case checkMicrophonePermission

    public var maxReplyBytes: Int {
        switch self {
        case .readShareItem:
            return NativeIntakeLimits.maxReadReplyBytes
        case .drainPending:
            return NativeIntakeLimits.maxDrainReplyBytes
        case .ready, .clearShare, .checkMicrophonePermission:
            return ImpromptuConstants.maxEnvelopeBytes
        }
    }

    public static func decode(_ envelope: BridgeEnvelope) throws -> NativeIntakeRequest {
        let args = envelope.args
        switch envelope.op {
        case "ready":
            try requireOnlyKeys([], in: args, op: envelope.op)
            return .ready

        case "drainPending":
            try requireOnlyKeys([], in: args, op: envelope.op)
            return .drainPending

        case "readShareItem":
            try requireOnlyKeys(["id", "path", "offset", "length"], in: args, op: envelope.op)
            guard let rawId = args["id"]?.stringValue,
                  let id = try? ShareInboxStore.validateShareId(rawId) else {
                throw BridgeError.invalidArguments("readShareItem requires a canonical UUIDv4 'id'")
            }
            guard let rawPath = args["path"]?.stringValue,
                  let path = try? ShareSanitizer.validateRelativePath(rawPath) else {
                throw BridgeError.invalidArguments("readShareItem requires a safe share-relative 'path'")
            }
            let offset: Int64
            if let rawOffset = args["offset"], !rawOffset.isNull {
                guard let parsed = rawOffset.safeInt64Value, parsed >= 0 else {
                    throw BridgeError.invalidArguments("readShareItem 'offset' must be a non-negative integer")
                }
                offset = parsed
            } else {
                offset = 0
            }
            let length: Int
            if let rawLength = args["length"], !rawLength.isNull {
                guard let parsed = rawLength.safeInt64Value,
                      parsed >= 1,
                      parsed <= Int64(NativeIntakeLimits.maxReadChunkBytes) else {
                    throw BridgeError.invalidArguments(
                        "readShareItem 'length' must be 1...\(NativeIntakeLimits.maxReadChunkBytes)"
                    )
                }
                length = Int(parsed)
            } else {
                length = NativeIntakeLimits.defaultReadChunkBytes
            }
            return .readShareItem(id: id, path: path, offset: offset, length: length)

        case "clearShare":
            try requireOnlyKeys(["id"], in: args, op: envelope.op)
            guard let rawId = args["id"]?.stringValue,
                  let id = try? ShareInboxStore.validateShareId(rawId) else {
                throw BridgeError.invalidArguments("clearShare requires a canonical UUIDv4 'id'")
            }
            return .clearShare(id: id)

        case "checkMicrophonePermission":
            try requireOnlyKeys([], in: args, op: envelope.op)
            return .checkMicrophonePermission

        default:
            throw BridgeError.unknownOp(envelope.op)
        }
    }

    private static func requireOnlyKeys(_ allowed: Set<String>, in args: [String: JSONValue], op: String) throws {
        for key in args.keys where !allowed.contains(key) {
            throw BridgeError.invalidArguments("unexpected argument '\(key)' for \(op)")
        }
    }
}

/// Per-surface frame/origin verification and rate limiter for `ImpNativeIntake`.
public struct NativeIntakeGate: Sendable {
    private var bucket: TokenBucket

    public init(
        ratePerSecond: Double = ImpromptuConstants.bridgeRatePerSecond,
        burst: Double = ImpromptuConstants.bridgeRateBurst
    ) {
        self.bucket = TokenBucket(ratePerSecond: ratePerSecond, burst: burst)
    }

    public mutating func authorizeZoneA(
        frame: FrameContext,
        body: Any,
        now: TimeInterval
    ) throws -> NativeIntakeRequest {
        try FrameGuard.verifyZoneA(frame)
        return try authorizeBody(body, now: now)
    }

    public mutating func authorizeZoneB(
        frame: FrameContext,
        pairedServer: NormalizedServerURL,
        body: Any,
        now: TimeInterval
    ) throws -> NativeIntakeRequest {
        try FrameGuard.verifyZoneB(frame, pairedServer: pairedServer)
        return try authorizeBody(body, now: now)
    }

    private mutating func authorizeBody(_ body: Any, now: TimeInterval) throws -> NativeIntakeRequest {
        guard bucket.consume(now: now) else {
            throw BridgeError.rateLimited
        }
        let envelope = try BridgeEnvelope.parse(body: body, rejectTier1Keys: true)
        return try NativeIntakeRequest.decode(envelope)
    }
}

/// Document-start `window.ImpNativeIntake` shim and `callAsyncJavaScript` dispatch helpers.
public enum NativeIntakeScripts {
    public static func makeZoneABootstrapScript() -> String {
        makeBootstrapScript(
            allowedOrigin: "\(ImpromptuConstants.zoneAScheme)://\(ImpromptuConstants.zoneAHost)",
            basePath: ""
        )
    }

    public static func makeBootstrapScript(for pairedServer: NormalizedServerURL) -> String {
        makeBootstrapScript(
            allowedOrigin: pairedServer.origin.serialized,
            basePath: pairedServer.basePath
        )
    }

    public static func makeBootstrapScript(allowedOrigin: String, basePath: String) -> String {
        let originJSON = (try? JSONValue.string(allowedOrigin).encodeString()) ?? "\"\""
        let basePathJSON = (try? JSONValue.string(basePath).encodeString()) ?? "\"\""
        let handlerName = ImpromptuConstants.nativeIntakeHandlerName
        let pendingName = ImpromptuConstants.nativeActionPendingGlobal
        return """
        (() => {
          'use strict';
          if (window.top !== window) return;
          const ALLOWED_ORIGIN = \(originJSON);
          const BASE_PATH = \(basePathJSON);
          const loc = window.location;
          if (!loc) return;
          const actualOrigin = (loc.origin && loc.origin !== 'null')
            ? loc.origin
            : (ALLOWED_ORIGIN === 'capacitor://localhost' && loc.protocol === 'capacitor:' && loc.host === 'localhost'
                ? 'capacitor://localhost'
                : '');
          if (actualOrigin !== ALLOWED_ORIGIN) return;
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
          if (!Array.isArray(window.\(pendingName))) {
            window.\(pendingName) = [];
          }
          if (Object.prototype.hasOwnProperty.call(window, '\(handlerName)')) return;
          const wk = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.\(handlerName);
          if (!wk || typeof wk.postMessage !== 'function') return;
          const postRaw = wk.postMessage.bind(wk);
          let seq = 0;
          const toBridgeError = (raw) => {
            const text = typeof raw === 'string' ? raw : (raw && typeof raw.message === 'string' ? raw.message : '');
            let code = 'bridge_error';
            let message = text || 'Native intake bridge error.';
            if (text && text.charAt(0) === '{') {
              try {
                const parsed = JSON.parse(text);
                if (parsed && typeof parsed.code === 'string') code = parsed.code;
                if (parsed && typeof parsed.message === 'string') message = parsed.message;
              } catch (_) {}
            }
            const err = new Error(message);
            err.code = code;
            return err;
          };
          const call = (op, args) => {
            seq += 1;
            const envelope = { v: 1, id: 'ni-' + String(seq), op, args };
            return Promise.resolve().then(() => postRaw(envelope)).catch((err) => {
              throw toBridgeError(err);
            });
          };
          const api = Object.freeze({
            ready: () => call('ready', {}),
            drainPending: async () => {
              const res = await call('drainPending', {});
              const local = Array.isArray(window.\(pendingName)) ? window.\(pendingName).splice(0) : [];
              const remote = res && Array.isArray(res.actions) ? res.actions : [];
              return { actions: local.concat(remote) };
            },
            readShareItem: (opts) => {
              if (!opts || typeof opts !== 'object' || Array.isArray(opts)) {
                return Promise.reject(toBridgeError('{"code":"invalid_envelope","message":"readShareItem requires an options object."}'));
              }
              const args = { id: opts.id, path: opts.path };
              if (opts.offset !== undefined && opts.offset !== null) args.offset = opts.offset;
              if (opts.length !== undefined && opts.length !== null) args.length = opts.length;
              return call('readShareItem', args);
            },
            clearShare: (opts) => {
              if (!opts || typeof opts !== 'object' || Array.isArray(opts)) {
                return Promise.reject(toBridgeError('{"code":"invalid_envelope","message":"clearShare requires an options object."}'));
              }
              return call('clearShare', { id: opts.id });
            },
            checkMicrophonePermission: () => call('checkMicrophonePermission', {}),
          });
          Object.defineProperty(window, '\(handlerName)', {
            value: api,
            writable: false,
            enumerable: true,
            configurable: false,
          });
        })();
        """
    }

    /// Invoked via `WKWebView.callAsyncJavaScript` with `payload`, `seq` (String), and
    /// `trackKey` (non-empty only for Zone A so unconsumed actions can be reclaimed on
    /// Zone A → Workbench transition). Returns `true` if JS synchronously consumed `payload`.
    public static let dispatchActionScript: String = """
    if (!Array.isArray(window.__impPendingNativeActions)) {
      window.__impPendingNativeActions = [];
    }
    window.__impPendingNativeActions.push(payload);
    let consumed = false;
    if (typeof window.__impDispatchNativeAction === 'function') {
      try {
        if (window.__impDispatchNativeAction(payload) === true) {
          consumed = true;
        }
      } catch (_) {}
    }
    try {
      window.dispatchEvent(new CustomEvent('imp:native-action', { detail: payload }));
    } catch (_) {}
    const cur = window.__impPendingNativeActions;
    if (consumed && Array.isArray(cur)) {
      const idx = cur.indexOf(payload);
      if (idx !== -1) cur.splice(idx, 1);
    } else if (!consumed && (!Array.isArray(cur) || cur.indexOf(payload) === -1)) {
      consumed = true;
    }
    if (!consumed && typeof trackKey === 'string' && trackKey.length > 0) {
      const sym = Symbol.for(trackKey);
      let map = window[sym];
      if (!(map instanceof Map)) {
        map = new Map();
        Object.defineProperty(window, sym, {
          value: map,
          enumerable: false,
          configurable: false,
          writable: false,
        });
      }
      map.set(seq, payload);
    }
    return consumed;
    """

    /// Atomically removes still-unconsumed tracked payloads from Zone A's
    /// `window.__impPendingNativeActions` and returns their `seq` strings.
    public static let reclaimZoneAActionsScript: String = """
    const sym = Symbol.for(trackKey);
    const map = window[sym];
    const cur = window.__impPendingNativeActions;
    const reclaimed = [];
    if (!(map instanceof Map) || !Array.isArray(cur)) {
      return reclaimed;
    }
    for (let i = 0; i < seqs.length; i += 1) {
      const seq = seqs[i];
      const ref = map.get(seq);
      map.delete(seq);
      if (!ref) continue;
      const idx = cur.indexOf(ref);
      if (idx !== -1) {
        cur.splice(idx, 1);
        reclaimed.push(seq);
      }
    }
    return reclaimed;
    """
}
