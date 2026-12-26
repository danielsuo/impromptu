import Foundation
import XCTest
@testable import ImpromptuIOSCore

final class HostConstraintsBridgeTests: XCTestCase {
    func testNetworkEnvironmentDefaultsAndHostConstraintsProjection() throws {
        let baseline = NetworkEnvironment(isSatisfied: true)
        XCTAssertFalse(baseline.isConstrained)
        XCTAssertFalse(baseline.isLowPowerMode)
        XCTAssertEqual(baseline.hostConstraints, .none)
        XCTAssertEqual(
            baseline.hostConstraints.toJSONValue(),
            .object(["lowData": .bool(false), "lowPower": .bool(false)])
        )

        let constrained = NetworkEnvironment(
            isSatisfied: true,
            isExpensive: true,
            isConstrained: true,
            availableStorageBytes: 500 * 1024 * 1024,
            isLowPowerMode: true
        )
        XCTAssertEqual(
            constrained.hostConstraints,
            HostConstraints(lowData: true, lowPower: true)
        )
        XCTAssertEqual(
            constrained.hostConstraints.toJSONValue(),
            .object(["lowData": .bool(true), "lowPower": .bool(true)])
        )
        XCTAssertNoThrow(try constrained.hostConstraints.toJSONValue().validate(rejectTier1Keys: true))
    }

    func testZoneANativeEventEncodesHostConstraints() throws {
        let event = ZoneANativeEvent.hostConstraints(HostConstraints(lowData: true, lowPower: false))
        let json = event.toJSONValue()
        XCTAssertEqual(
            json,
            .object([
                "type": .string("host_constraints"),
                "lowData": .bool(true),
                "lowPower": .bool(false),
            ])
        )
        XCTAssertNoThrow(try json.validate(rejectTier1Keys: true))
    }

    func testCapabilitiesAndBootstrapSeedInitialConstraintsAndBudgetConstants() throws {
        XCTAssertTrue(ImpromptuConstants.impHostCapabilities.contains("constraints.v1"))
        XCTAssertTrue(ImpromptuConstants.impHostDemoCapabilities.contains("constraints.v1"))
        XCTAssertEqual(ImpromptuConstants.maxMobileJSHeapBytes, 35 * 1024 * 1024)
        XCTAssertEqual(ImpromptuConstants.maxMobileThumbBlobCacheBytes, 32 * 1024 * 1024)
        XCTAssertEqual(ImpromptuConstants.maxMobileThumbBlobEntryBytes, 1 * 1024 * 1024)

        let server = try NormalizedServerURL.parse("https://lab.example.com/imp", requireExplicitScheme: true)
        let initial = HostConstraints(lowData: false, lowPower: true)
        let encoded = try initial.toJSONValue().encodeString()
        let script = ImpHostScripts.makeBootstrapScript(
            pairedServer: server,
            eventChannel: "__imp_ch",
            eventToken: "imp_tok",
            initialInsets: .zero,
            enableOfflineBootGuard: false,
            capabilities: ImpromptuConstants.impHostCapabilities,
            isDemoContext: false,
            initialConstraints: initial
        )
        XCTAssertFalse(script.contains("__IMP_HOST_INITIAL_CONSTRAINTS__"))
        XCTAssertTrue(script.contains("normalizeConstraints(\(encoded))"))
        XCTAssertTrue(script.contains("\"constraints.v1\""))
        XCTAssertTrue(script.contains("data-low-power"))
        XCTAssertTrue(script.contains("data-low-data"))
        XCTAssertTrue(script.contains("imp.prefetch.hint.v1"))
        XCTAssertTrue(script.contains("imp.prefetch.v1"))
        XCTAssertTrue(script.contains("kind === 'constraints'"))
    }
}
