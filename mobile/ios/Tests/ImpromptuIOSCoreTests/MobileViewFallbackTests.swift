import Foundation
import XCTest
@testable import ImpromptuIOSCore

final class MobileViewFallbackTests: XCTestCase {
    private func makeRaceBlock(includeTier1: Bool, includeModule: Bool = false) -> MobilePackageBlockSpec {
        var offers: [MobileRepresentationOffer] = [
            MobileRepresentationOffer(
                paradigm: MobileViewFallbackResolver.paradigmFrameV1,
                offline: "online_only",
                entry: "ui/dist/board.js"
            ),
        ]
        if includeModule {
            offers.append(
                MobileRepresentationOffer(
                    paradigm: MobileViewFallbackResolver.paradigmModuleV1,
                    offline: "interactive",
                    entry: "ui/dist/index.js"
                )
            )
        }
        if includeTier1 {
            offers.append(
                MobileRepresentationOffer(
                    paradigm: MobileViewFallbackResolver.paradigmViewV1,
                    offline: "snapshot",
                    specRef: "ui/race.view.json"
                )
            )
        }
        return MobilePackageBlockSpec(
            kind: "race.board",
            title: "Race Board",
            representations: offers
        )
    }

    func testProtocolRefsRequiresTier1DeclarativeRepresentation() throws {
        XCTAssertThrowsError(
            try MobileViewFallbackResolver.validateMobileUISlot(
                protocolRefs: ["race@1"],
                requiresTier1Fallback: nil,
                blocks: [makeRaceBlock(includeTier1: false)]
            )
        ) { error in
            XCTAssertEqual(error as? MobileViewFallbackError, .missingTier1Fallback(blockKind: "race.board"))
        }

        try MobileViewFallbackResolver.validateMobileUISlot(
            protocolRefs: ["race@1"],
            requiresTier1Fallback: nil,
            blocks: [makeRaceBlock(includeTier1: true)]
        )
    }

    func testDirectStoreFallsBackFromFrameToTier1ImpView() {
        let plan = MobileViewFallbackResolver.resolve(
            surface: .directStore,
            block: makeRaceBlock(includeTier1: true, includeModule: true),
            protocolRefs: ["race@1"],
            scopeId: "ac_scope:race-1",
            scopeProtocolRef: "race@1",
            ring: .ring1a,
            seededViewClasses: [
                "race.board": .object([
                    "v": .int(1),
                    "id": .string("race-view"),
                    "title": .string("Race Overview"),
                ]),
            ]
        )

        guard case let .tier1Declarative(blockKind, paradigm, _, viewSpec, banner) = plan else {
            return XCTFail("Expected tier1Declarative plan, got \(plan)")
        }
        XCTAssertEqual(blockKind, "race.board")
        XCTAssertEqual(paradigm, MobileViewFallbackResolver.paradigmViewV1)
        XCTAssertEqual(viewSpec?.objectValue?["id"]?.stringValue, "race-view")
        XCTAssertEqual(banner?.code, .directStoreTier1Fallback)
    }

    func testProtocolVersionMismatchFallsBackToAcMoveInspectorWithBanner() {
        let moveNodes: [JSONValue] = [
            .object([
                "id": .string("ac_move:002"),
                "kind": .string("ac.move"),
                "tags": .array([.string("ac.move")]),
                "body": .object([
                    "scope_id": .string("ac_scope:race-2"),
                    "protocol_ref": .string("race@2"),
                    "move_kind": .string("propose_candidate"),
                    "role": .string("solver"),
                    "observed": .object([
                        "caller": .string("agent:worker1"),
                        "record_time_ms": .int(2000),
                    ]),
                    "payload": .object(["candidate": .string("b")]),
                ]),
            ]),
            .object([
                "id": .string("ac_move:001"),
                "kind": .string("ac.move"),
                "tags": .array([.string("ac.move")]),
                "body": .object([
                    "scope_id": .string("ac_scope:race-2"),
                    "protocol_ref": .string("race@2"),
                    "move_kind": .string("open_race"),
                    "role": .string("coordinator"),
                    "observed": .object([
                        "caller": .string("human:owner"),
                        "record_time_ms": .int(1000),
                    ]),
                    "payload": .object(["goal": .string("latency")]),
                ]),
            ]),
            .object([
                "id": .string("ac_move:unscoped"),
                "kind": .string("ac.move"),
                "tags": .array([.string("ac.move")]),
                "body": .object([
                    "scope_id": .string(""),
                    "protocol_ref": .string("race@2"),
                    "move_kind": .string("leaked_unscoped"),
                    "role": .string("solver"),
                ]),
            ]),
            .object([
                "id": .string("ac_move:other"),
                "kind": .string("ac.move"),
                "tags": .array([.string("ac.move")]),
                "body": .object([
                    "scope_id": .string("ac_scope:other"),
                    "protocol_ref": .string("race@2"),
                    "move_kind": .string("leaked_other"),
                    "role": .string("solver"),
                ]),
            ]),
        ]

        let plan = MobileViewFallbackResolver.resolve(
            surface: .zoneBWebHost(serverSupportsFrames: true),
            block: makeRaceBlock(includeTier1: true, includeModule: true),
            protocolRefs: ["race@1"],
            requiresTier1Fallback: true,
            scopeId: "ac_scope:race-2",
            scopeProtocolRef: "race@2",
            ring: .ring1a,
            supportedModuleKinds: ["race.board"],
            acMoveNodes: moveNodes
        )

        guard case let .acMoveTimelineInspector(_, scopeId, banner, moves) = plan else {
            return XCTFail("Expected acMoveTimelineInspector plan, got \(plan)")
        }
        XCTAssertEqual(scopeId, "ac_scope:race-2")
        XCTAssertEqual(banner.code, .protocolVersionMismatch)
        XCTAssertEqual(moves.map(\.moveKind), ["open_race", "propose_candidate"])
    }

    func testProtoPollutedViewSpecAndWebHostRequiredCard() {
        let pollutedPlan = MobileViewFallbackResolver.resolve(
            surface: .directStore,
            block: makeRaceBlock(includeTier1: true),
            protocolRefs: ["race@1"],
            scopeId: "ac_scope:race-3",
            scopeProtocolRef: "race@1",
            ring: .ring2,
            seededViewClasses: [
                "race.board": .object([
                    "__proto__": .object(["polluted": .bool(true)]),
                ]),
            ]
        )
        guard case let .acMoveTimelineInspector(_, _, banner, _) = pollutedPlan else {
            return XCTFail("Expected corruptViewSpecFallback inspector, got \(pollutedPlan)")
        }
        XCTAssertEqual(banner.code, .corruptViewSpecFallback)

        let protoMethodPolluted = MobileViewFallbackResolver.resolve(
            surface: .directStore,
            block: makeRaceBlock(includeTier1: true),
            protocolRefs: ["race@1"],
            scopeId: "ac_scope:race-4",
            scopeProtocolRef: "race@1",
            ring: .ring2,
            seededViewClasses: [
                "race.board": .object([
                    "hasOwnProperty": .bool(false),
                ]),
            ]
        )
        guard case let .acMoveTimelineInspector(_, _, protoMethodBanner, _) = protoMethodPolluted else {
            return XCTFail("Expected 13-key proto rejection, got \(protoMethodPolluted)")
        }
        XCTAssertEqual(protoMethodBanner.code, .corruptViewSpecFallback)

        let watchPlan = MobileViewFallbackResolver.resolve(
            surface: .directStore,
            block: makeRaceBlock(includeTier1: false),
            protocolRefs: [],
            requiresTier1Fallback: false,
            ring: .ring2
        )
        guard case let .webHostRequiredCard(_, _, message, _) = watchPlan else {
            return XCTFail("Expected webHostRequiredCard, got \(watchPlan)")
        }
        XCTAssertEqual(message, "Open in web host for interactive view")
    }
}
