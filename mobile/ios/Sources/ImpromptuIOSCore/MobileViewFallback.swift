import Foundation

/// Server-assigned trust ring mirroring `core::pkg::TrustRing`.
public enum MobileTrustRing: String, Codable, Equatable, Sendable {
    case ring0
    case ring1a
    case ring1b
    case ring2
    case ring3a
    case ring3b

    public var allowsSameOriginModule: Bool {
        self == .ring1a || self == .ring1b
    }

    public var allowsSandboxedFrame: Bool {
        self != .ring0 && self != .ring3b
    }
}

/// Mobile host rendering surface (`DirectStoreAppCoordinator` vs Zone B web host).
public enum MobileRenderSurface: Equatable, Sendable {
    case directStore
    case zoneBWebHost(serverSupportsFrames: Bool)
}

/// Declarative vs interactive representation offer declared on a `[[ui.blocks]]` spec.
public struct MobileRepresentationOffer: Codable, Equatable, Sendable {
    public let paradigm: String
    public let minVersion: UInt32
    public let maxVersion: UInt32
    public let offline: String
    public let entry: String?
    public let specRef: String?
    public let resourceUri: String?

    public init(
        paradigm: String,
        minVersion: UInt32 = 1,
        maxVersion: UInt32 = 1,
        offline: String = "snapshot",
        entry: String? = nil,
        specRef: String? = nil,
        resourceUri: String? = nil
    ) {
        self.paradigm = paradigm
        self.minVersion = minVersion
        self.maxVersion = maxVersion
        self.offline = offline
        self.entry = entry
        self.specRef = specRef
        self.resourceUri = resourceUri
    }

    public var isDeclarativeTier1: Bool {
        MobileViewFallbackResolver.declarativeParadigms.contains(paradigm)
    }
}

/// Package UI block specification evaluated at the mobile/iOS boundary.
public struct MobilePackageBlockSpec: Codable, Equatable, Sendable {
    public let kind: String
    public let title: String
    public let representations: [MobileRepresentationOffer]

    public init(
        kind: String,
        title: String,
        representations: [MobileRepresentationOffer]
    ) {
        self.kind = kind
        self.title = title
        self.representations = representations
    }
}

public enum MobileFallbackBannerCode: String, Codable, Equatable, Sendable {
    case protocolVersionMismatch = "protocol_version_mismatch"
    case directStoreTier1Fallback = "direct_store_tier1_fallback"
    case unsupportedInteractiveView = "unsupported_interactive_view"
    case corruptViewSpecFallback = "corrupt_view_spec_fallback"
}

public struct MobileFallbackBanner: Codable, Equatable, Sendable {
    public let code: MobileFallbackBannerCode
    public let title: String
    public let message: String
    public let scopeProtocolRef: String?
    public let supportedProtocolRefs: [String]

    public init(
        code: MobileFallbackBannerCode,
        title: String,
        message: String,
        scopeProtocolRef: String? = nil,
        supportedProtocolRefs: [String] = []
    ) {
        self.code = code
        self.title = title
        self.message = message
        self.scopeProtocolRef = scopeProtocolRef
        self.supportedProtocolRefs = supportedProtocolRefs
    }
}

public struct MobileAcMoveTimelineEntry: Codable, Equatable, Sendable {
    public let nodeId: String
    public let scopeId: String
    public let protocolRef: String
    public let moveKind: String
    public let role: String
    public let caller: String
    public let timestampMs: Int64
    public let summary: String
    public let payloadPreview: String

    public init(
        nodeId: String,
        scopeId: String,
        protocolRef: String,
        moveKind: String,
        role: String,
        caller: String,
        timestampMs: Int64,
        summary: String,
        payloadPreview: String
    ) {
        self.nodeId = nodeId
        self.scopeId = scopeId
        self.protocolRef = protocolRef
        self.moveKind = moveKind
        self.role = role
        self.caller = caller
        self.timestampMs = timestampMs
        self.summary = summary
        self.payloadPreview = payloadPreview
    }
}

public enum MobileRenderPlan: Equatable, Sendable {
    case tier3Module(blockKind: String, paradigm: String, entry: String?)
    case tier2Frame(blockKind: String, paradigm: String, entry: String?)
    case tier1Declarative(
        blockKind: String,
        paradigm: String,
        specRef: String?,
        viewSpec: JSONValue?,
        banner: MobileFallbackBanner?
    )
    case acMoveTimelineInspector(
        blockKind: String,
        scopeId: String?,
        banner: MobileFallbackBanner,
        moves: [MobileAcMoveTimelineEntry]
    )
    case webHostRequiredCard(
        blockKind: String,
        title: String,
        message: String,
        banner: MobileFallbackBanner
    )
}

public enum MobileViewFallbackError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidProtocolRef(String)
    case missingTier1Fallback(blockKind: String)

    public var description: String {
        switch self {
        case let .invalidProtocolRef(raw):
            return "Invalid protocol_ref '\(raw)' (expected <name>@<major>)."
        case let .missingTier1Fallback(blockKind):
            return "UI block '\(blockKind)' requires at least one Tier-1 declarative representation (e.g. imp.view@1)."
        }
    }
}

/// Deterministic Three-Tier UI rendering & direct-Store fallback resolver (`specs/packages.md` §§4.2, 4.4, `FB-8`).
public enum MobileViewFallbackResolver {
    public static let paradigmModuleV1 = "imp.module@1"
    public static let paradigmFrameV1 = "imp.frame@1"
    public static let paradigmMcpApp = "mcp.app@2026-01-26"
    public static let paradigmViewV1 = "imp.view@1"
    public static let paradigmDocV1 = "imp.doc@1"
    public static let paradigmMarkdownV1 = "imp.markdown@1"
    public static let paradigmA2UIV1 = "a2ui@1"

    public static let declarativeParadigms: [String] = [
        paradigmViewV1,
        paradigmDocV1,
        paradigmMarkdownV1,
        paradigmA2UIV1,
    ]

    public static let maxAcMovePreviewChars = 240

    /// All 13 JavaScript `Object.prototype` pollution keys matching `core::pkg::PROTO_POLLUTION_KEYS`.
    public static let forbiddenProtoKeys13: Set<String> = [
        "__proto__",
        "prototype",
        "constructor",
        "toString",
        "valueOf",
        "hasOwnProperty",
        "isPrototypeOf",
        "propertyIsEnumerable",
        "toLocaleString",
        "__defineGetter__",
        "__defineSetter__",
        "__lookupGetter__",
        "__lookupSetter__",
    ]

    public static func hasForbiddenProtoKey(_ value: JSONValue, depth: Int = 0) -> Bool {
        guard depth <= 24 else { return true }
        switch value {
        case let .object(dict):
            return dict.contains { key, val in
                forbiddenProtoKeys13.contains(key) || hasForbiddenProtoKey(val, depth: depth + 1)
            }
        case let .array(items):
            return items.contains { hasForbiddenProtoKey($0, depth: depth + 1) }
        default:
            return false
        }
    }

    public static func parseProtocolRef(_ raw: String) throws -> (name: String, major: UInt16) {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let atIdx = trimmed.firstIndex(of: "@") else {
            throw MobileViewFallbackError.invalidProtocolRef(raw)
        }
        let name = String(trimmed[..<atIdx])
        let majStr = String(trimmed[trimmed.index(after: atIdx)...])
        guard !name.isEmpty,
              !forbiddenProtoKeys13.contains(name),
              name.unicodeScalars.allSatisfy({
                  ($0.value >= 0x61 && $0.value <= 0x7A)
                      || ($0.value >= 0x30 && $0.value <= 0x39)
                      || $0 == "_" || $0 == "-" || $0 == "."
              }),
              !majStr.isEmpty,
              !(majStr.count > 1 && majStr.hasPrefix("0")),
              let major = UInt16(majStr),
              major >= 1 else {
            throw MobileViewFallbackError.invalidProtocolRef(raw)
        }
        return (name, major)
    }

    /// Enforces `FB-8`: whenever `requiresTier1Fallback` is true (default when `protocolRefs` is non-empty),
    /// every block MUST declare at least one Tier-1 declarative representation.
    public static func validateMobileUISlot(
        protocolRefs: [String],
        requiresTier1Fallback: Bool?,
        blocks: [MobilePackageBlockSpec]
    ) throws {
        for pref in protocolRefs {
            _ = try parseProtocolRef(pref)
        }
        let effective = requiresTier1Fallback ?? !protocolRefs.isEmpty
        guard effective else { return }
        for block in blocks where !block.representations.contains(where: \.isDeclarativeTier1) {
            throw MobileViewFallbackError.missingTier1Fallback(blockKind: block.kind)
        }
    }

    public static func buildAcMoveTimelineEntries(
        nodes: [JSONValue],
        scopeIdFilter: String? = nil
    ) -> [MobileAcMoveTimelineEntry] {
        let trimmedScopeFilter = scopeIdFilter?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveScopeFilter = (trimmedScopeFilter?.isEmpty == false) ? trimmedScopeFilter : nil
        var entries: [MobileAcMoveTimelineEntry] = []
        for node in nodes {
            guard (try? node.validate(maxDepth: 24, rejectTier1Keys: false)) != nil,
                  !hasForbiddenProtoKey(node),
                  let obj = node.objectValue else {
                continue
            }
            let kind = obj["kind"]?.stringValue ?? ""
            let hasTag = obj["tags"]?.arrayValue?.contains(where: { $0.stringValue == "ac.move" }) ?? false
            guard kind == "ac.move" || hasTag else { continue }
            let body = obj["body"]?.objectValue ?? obj
            let scopeId = body["scope_id"]?.stringValue ?? ""
            if let expectedScope = effectiveScopeFilter, scopeId != expectedScope {
                continue
            }
            let nodeId = obj["id"]?.stringValue ?? ""
            let protocolRef = body["protocol_ref"]?.stringValue ?? ""
            let moveKind = body["move_kind"]?.stringValue ?? body["kind"]?.stringValue ?? "move"
            let role = body["role"]?.stringValue ?? "participant"
            let observed = body["observed"]?.objectValue
            let caller = observed?["caller"]?.stringValue ?? body["caller"]?.stringValue ?? "unknown"
            let timestampMs = observed?["record_time_ms"]?.safeInt64Value
                ?? obj["created_at_ms"]?.safeInt64Value
                ?? body["timestamp_ms"]?.safeInt64Value
                ?? 0
            let summary = body["summary"]?.stringValue ?? "\(moveKind) by \(caller) (\(role))"
            let payloadRaw = (try? (body["payload"] ?? .object([:])).encodeString()) ?? "{}"
            let preview: String
            if payloadRaw.count > maxAcMovePreviewChars {
                preview = String(payloadRaw.prefix(maxAcMovePreviewChars)) + "..."
            } else {
                preview = payloadRaw
            }
            entries.append(
                MobileAcMoveTimelineEntry(
                    nodeId: nodeId,
                    scopeId: scopeId,
                    protocolRef: protocolRef,
                    moveKind: moveKind,
                    role: role,
                    caller: caller,
                    timestampMs: timestampMs,
                    summary: summary,
                    payloadPreview: preview
                )
            )
        }
        entries.sort {
            if $0.timestampMs != $1.timestampMs {
                return $0.timestampMs < $1.timestampMs
            }
            return $0.nodeId < $1.nodeId
        }
        return entries
    }

    public static func resolve(
        surface: MobileRenderSurface,
        block: MobilePackageBlockSpec,
        protocolRefs: [String] = [],
        requiresTier1Fallback: Bool? = nil,
        scopeId: String? = nil,
        scopeProtocolRef: String? = nil,
        ring: MobileTrustRing,
        tainted: Bool = false,
        supportedModuleKinds: Set<String> = [],
        seededViewClasses: [String: JSONValue] = [:],
        acMoveNodes: [JSONValue] = []
    ) -> MobileRenderPlan {
        let protocolCompatible = isProtocolCompatible(
            scopeProtocolRef: scopeProtocolRef,
            supportedRefs: protocolRefs
        )
        let hasInteractiveOffer = block.representations.contains { offer in
            offer.paradigm == paradigmModuleV1
                || offer.paradigm == paradigmFrameV1
                || offer.paradigm == paradigmMcpApp
        }

        if protocolCompatible && !tainted && ring.allowsSameOriginModule,
           let moduleOffer = firstOffer(in: block.representations, matching: [paradigmModuleV1]) {
            let canHostModule: Bool
            switch surface {
            case .zoneBWebHost:
                canHostModule = true
            case .directStore:
                canHostModule = supportedModuleKinds.contains(block.kind)
            }
            if canHostModule {
                return .tier3Module(
                    blockKind: block.kind,
                    paradigm: moduleOffer.paradigm,
                    entry: moduleOffer.entry
                )
            }
        }

        if protocolCompatible && !tainted && ring.allowsSandboxedFrame,
           case .zoneBWebHost(serverSupportsFrames: true) = surface,
           let frameOffer = firstOffer(in: block.representations, matching: [paradigmFrameV1, paradigmMcpApp]) {
            return .tier2Frame(
                blockKind: block.kind,
                paradigm: frameOffer.paradigm,
                entry: frameOffer.entry
            )
        }

        let versionBanner: MobileFallbackBanner? = protocolCompatible
            ? nil
            : MobileFallbackBanner(
                code: .protocolVersionMismatch,
                title: "Protocol version fallback",
                message: "Scope protocol '\(scopeProtocolRef ?? "<unknown>")' is outside supported UI protocol_refs [\(protocolRefs.joined(separator: ", "))]; showing safe declarative fallback.",
                scopeProtocolRef: scopeProtocolRef,
                supportedProtocolRefs: protocolRefs
            )

        let directStoreBanner: MobileFallbackBanner?
        if hasInteractiveOffer, case .directStore = surface {
            directStoreBanner = MobileFallbackBanner(
                code: .directStoreTier1Fallback,
                title: "Direct-Store Tier-1 view",
                message: "Interactive view for '\(block.kind)' requires a web host; rendering zero-JS Tier-1 view directly from Store.",
                scopeProtocolRef: scopeProtocolRef,
                supportedProtocolRefs: protocolRefs
            )
        } else {
            directStoreBanner = nil
        }

        let moves = buildAcMoveTimelineEntries(nodes: acMoveNodes, scopeIdFilter: scopeId)

        if let tier1Offer = firstOffer(in: block.representations, matching: declarativeParadigms) {
            switch lookupValidViewSpec(block: block, offer: tier1Offer, seededViewClasses: seededViewClasses) {
            case let .valid(spec):
                return .tier1Declarative(
                    blockKind: block.kind,
                    paradigm: tier1Offer.paradigm,
                    specRef: tier1Offer.specRef,
                    viewSpec: spec,
                    banner: versionBanner ?? directStoreBanner
                )
            case .missing:
                if versionBanner == nil
                    && moves.isEmpty
                    && (tier1Offer.specRef != nil || tier1Offer.paradigm != paradigmViewV1) {
                    return .tier1Declarative(
                        blockKind: block.kind,
                        paradigm: tier1Offer.paradigm,
                        specRef: tier1Offer.specRef,
                        viewSpec: nil,
                        banner: directStoreBanner
                    )
                }
            case let .invalid(reason):
                return .acMoveTimelineInspector(
                    blockKind: block.kind,
                    scopeId: scopeId,
                    banner: MobileFallbackBanner(
                        code: .corruptViewSpecFallback,
                        title: "Declarative spec fallback",
                        message: "Rejected unsafe or malformed ViewSpec (\(reason)); showing generic ac.move timeline inspector.",
                        scopeProtocolRef: scopeProtocolRef,
                        supportedProtocolRefs: protocolRefs
                    ),
                    moves: moves
                )
            }
        }

        let requiresTier1 = requiresTier1Fallback ?? !protocolRefs.isEmpty
        if protocolCompatible
            && !requiresTier1
            && scopeId == nil
            && moves.isEmpty
            && hasInteractiveOffer,
           case .directStore = surface {
            return .webHostRequiredCard(
                blockKind: block.kind,
                title: block.title,
                message: "Open in web host for interactive view",
                banner: MobileFallbackBanner(
                    code: .unsupportedInteractiveView,
                    title: "Web host required",
                    message: "Open in web host for interactive view",
                    scopeProtocolRef: scopeProtocolRef,
                    supportedProtocolRefs: protocolRefs
                )
            )
        }

        let banner = versionBanner ?? MobileFallbackBanner(
            code: .unsupportedInteractiveView,
            title: "Generic ac.move timeline inspector",
            message: "No compatible Tier-1 ViewSpec available for '\(block.kind)'; rendering generic ac.move timeline inspector.",
            scopeProtocolRef: scopeProtocolRef,
            supportedProtocolRefs: protocolRefs
        )

        return .acMoveTimelineInspector(
            blockKind: block.kind,
            scopeId: scopeId,
            banner: banner,
            moves: moves
        )
    }

    private static func isProtocolCompatible(scopeProtocolRef: String?, supportedRefs: [String]) -> Bool {
        guard let raw = scopeProtocolRef?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty else {
            return true
        }
        guard let scopeParsed = try? parseProtocolRef(raw), !supportedRefs.isEmpty else {
            return false
        }
        return supportedRefs.contains { candidate in
            guard let sup = try? parseProtocolRef(candidate) else { return false }
            return sup.name == scopeParsed.name && sup.major == scopeParsed.major
        }
    }

    private static func firstOffer(
        in offers: [MobileRepresentationOffer],
        matching paradigms: [String]
    ) -> MobileRepresentationOffer? {
        for paradigm in paradigms {
            if let hit = offers.first(where: { $0.paradigm == paradigm }) {
                return hit
            }
        }
        return nil
    }

    private enum ViewSpecLookupResult {
        case valid(JSONValue)
        case missing
        case invalid(String)
    }

    private static func lookupValidViewSpec(
        block: MobilePackageBlockSpec,
        offer: MobileRepresentationOffer,
        seededViewClasses: [String: JSONValue]
    ) -> ViewSpecLookupResult {
        let keys = [block.kind, offer.specRef].compactMap { $0 }
        for key in keys {
            guard let spec = seededViewClasses[key] else { continue }
            do {
                try spec.validate(maxDepth: 24, rejectTier1Keys: false)
                guard !hasForbiddenProtoKey(spec) else {
                    return .invalid("view_class '\(key)' contains forbidden prototype key")
                }
                guard spec.objectValue != nil else {
                    return .invalid("view_class '\(key)' must be a JSON object")
                }
                return .valid(spec)
            } catch {
                return .invalid("\(error)")
            }
        }
        return .missing
    }
}
