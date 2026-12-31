import Foundation
import XCTest
@testable import ImpromptuIOSCore

final class StatusBarBridgeTests: XCTestCase {
    func testStatusBarSetStyleDecodesValidPayloadsAndNormalizesHex() throws {
        let darkTheme = try BridgeEnvelope.parse(
            data: Data("{\"v\":1,\"id\":\"1\",\"op\":\"statusBar.setStyle\",\"args\":{\"style\":\"light-content\",\"backgroundColor\":\"#282C34\"}}".utf8)
        )
        let decodedDark = try ImpHostRequest.decode(darkTheme)
        let expectedDark = try StatusBarAppearance(style: .lightContent, backgroundColor: "#282c34")
        XCTAssertEqual(decodedDark, .statusBarSetStyle(expectedDark))
        XCTAssertEqual(expectedDark.backgroundColor, "#282c34")
        XCTAssertEqual(expectedDark.rgb, StatusBarRGB(red: 0x28, green: 0x2C, blue: 0x34))
        XCTAssertFalse(decodedDark.requiresUserActivation)
        XCTAssertFalse(decodedDark.requiresOnline)

        let lightTheme = try BridgeEnvelope.parse(
            data: Data("{\"v\":1,\"id\":\"2\",\"op\":\"statusBar.setStyle\",\"args\":{\"style\":\"dark-content\",\"backgroundColor\":\"#f3f4f6\"}}".utf8)
        )
        let expectedLight = try StatusBarAppearance(style: .darkContent, backgroundColor: "#f3f4f6")
        XCTAssertEqual(try ImpHostRequest.decode(lightTheme), .statusBarSetStyle(expectedLight))
        XCTAssertEqual(expectedLight.rgb, StatusBarRGB(red: 0xF3, green: 0xF4, blue: 0xF6))

        let autoNoColor = try BridgeEnvelope.parse(
            data: Data("{\"v\":1,\"id\":\"3\",\"op\":\"statusBar.setStyle\",\"args\":{\"style\":\"auto\"}}".utf8)
        )
        let expectedAuto = try StatusBarAppearance(style: .auto, backgroundColor: nil)
        XCTAssertEqual(try ImpHostRequest.decode(autoNoColor), .statusBarSetStyle(expectedAuto))
        XCTAssertNil(expectedAuto.rgb)

        let nullColor = try BridgeEnvelope.parse(
            data: Data("{\"v\":1,\"id\":\"4\",\"op\":\"statusBar.setStyle\",\"args\":{\"style\":\"light-content\",\"backgroundColor\":null}}".utf8)
        )
        XCTAssertEqual(
            try ImpHostRequest.decode(nullColor),
            .statusBarSetStyle(try StatusBarAppearance(style: .lightContent, backgroundColor: nil))
        )
    }

    func testStatusBarSetStyleRejectsInvalidStyleColorAndCrossInstanceKeys() throws {
        let invalidArgs = [
            "{}",
            "{\"style\":\"dark\"}",
            "{\"style\":\"light\"}",
            "{\"style\":123}",
            "{\"style\":\"light-content\",\"backgroundColor\":\"\"}",
            "{\"style\":\"light-content\",\"backgroundColor\":\"#fff\"}",
            "{\"style\":\"light-content\",\"backgroundColor\":\"#282c34ff\"}",
            "{\"style\":\"light-content\",\"backgroundColor\":\"282c34\"}",
            "{\"style\":\"light-content\",\"backgroundColor\":\"#282c3g\"}",
            "{\"style\":\"light-content\",\"backgroundColor\":\"rgb(0,0,0)\"}",
            "{\"style\":\"light-content\",\"backgroundColor\":\" #282c34\"}",
            "{\"style\":\"light-content\",\"backgroundColor\":42}",
            "{\"style\":\"light-content\",\"pairing_id\":\"other\"}",
        ]
        for args in invalidArgs {
            let env = try BridgeEnvelope.parse(
                data: Data("{\"v\":1,\"id\":\"bad\",\"op\":\"statusBar.setStyle\",\"args\":\(args)}".utf8)
            )
            XCTAssertThrowsError(try ImpHostRequest.decode(env), "Expected rejection for args: \(args)")
        }
        XCTAssertNil(StatusBarAppearance.parseHexRGB("#12345é"))
    }

    func testStatusBarGateAllowsOfflineMainFrameWithoutGestureAndBlocksSubframes() throws {
        let paired = try NormalizedServerURL.parse("https://lab.example.com/imp", requireExplicitScheme: true)
        let okURL = try XCTUnwrap(URL(string: "https://lab.example.com/imp/?channel=sudoku"))
        let mainFrame = FrameContext(isMainFrame: true, securityOrigin: paired.origin, frameURL: okURL, webViewURL: okURL)
        let subFrame = FrameContext(isMainFrame: false, securityOrigin: paired.origin, frameURL: okURL, webViewURL: okURL)
        let body: [String: Any] = [
            "v": 1,
            "id": "sb-1",
            "op": "statusBar.setStyle",
            "args": ["style": "light-content", "backgroundColor": "#282c34"],
        ]
        var gate = ImpHostGate(pairedServer: paired)
        let req = try gate.authorize(frame: mainFrame, body: body, now: 1, isOnline: false)
        XCTAssertEqual(req, .statusBarSetStyle(try StatusBarAppearance(style: .lightContent, backgroundColor: "#282c34")))
        XCTAssertThrowsError(try gate.authorize(frame: subFrame, body: body, now: 2, isOnline: false))
    }

    func testCapabilitiesAndBootstrapAdvertiseStatusBarAndHostAttribute() throws {
        XCTAssertTrue(ImpromptuConstants.impHostCapabilities.contains("status_bar.v1"))
        XCTAssertTrue(ImpromptuConstants.impHostDemoCapabilities.contains("status_bar.v1"))

        let demoServer = try NormalizedServerURL.parse("http://127.0.0.1:45123", requireExplicitScheme: true)
        let script = ImpHostScripts.makeBootstrapScript(
            pairedServer: demoServer,
            eventChannel: "__demo_ch",
            eventToken: "demo_tok",
            initialInsets: SafeInsets(top: 59, right: 0, bottom: 34, left: 0, keyboard: 0),
            enableOfflineBootGuard: false,
            capabilities: ImpromptuConstants.impHostDemoCapabilities
        )
        XCTAssertTrue(script.contains("\"status_bar.v1\""))
        XCTAssertFalse(script.contains("setAttribute('data-imp-host'"))
        XCTAssertFalse(script.contains("--imp-inset-"))
        XCTAssertFalse(script.contains("data-imp-host-kb"))
        XCTAssertFalse(script.contains("data-imp-host-height"))
        XCTAssertTrue(script.contains("statusBar.setStyle"))
        XCTAssertTrue(script.contains("meta[name=\"theme-color\"]"))
    }

    func testHostAppearancePolicyScopesZoneAThemeAwayFromZoneB() throws {
        XCTAssertEqual(HostAppearancePolicy.windowThemeOverride, .system)
        // Zone A visible: follows Zone A's own theme preference.
        XCTAssertEqual(
            HostAppearancePolicy.resolvedStatusBarStyle(isZoneBVisible: false, zoneBAppearance: nil, zoneATheme: .dark),
            .lightContent
        )
        XCTAssertEqual(
            HostAppearancePolicy.resolvedStatusBarStyle(isZoneBVisible: false, zoneBAppearance: nil, zoneATheme: .light),
            .darkContent
        )
        XCTAssertEqual(
            HostAppearancePolicy.resolvedStatusBarStyle(isZoneBVisible: false, zoneBAppearance: nil, zoneATheme: .system),
            .auto
        )
        XCTAssertEqual(
            HostAppearancePolicy.resolvedBannerTheme(isZoneBVisible: false, zoneBAppearance: nil, zoneATheme: .dark),
            .dark
        )
        // Zone B visible: Zone A's .dark default must NEVER override Zone B `auto` / `nil`.
        XCTAssertEqual(
            HostAppearancePolicy.resolvedStatusBarStyle(isZoneBVisible: true, zoneBAppearance: nil, zoneATheme: .dark),
            .auto
        )
        XCTAssertEqual(
            HostAppearancePolicy.resolvedStatusBarStyle(
                isZoneBVisible: true,
                zoneBAppearance: try StatusBarAppearance(style: .auto),
                zoneATheme: .dark
            ),
            .auto
        )
        XCTAssertEqual(
            HostAppearancePolicy.resolvedStatusBarStyle(
                isZoneBVisible: true,
                zoneBAppearance: try StatusBarAppearance(style: .darkContent),
                zoneATheme: .dark
            ),
            .darkContent
        )
        XCTAssertEqual(
            HostAppearancePolicy.resolvedBannerTheme(isZoneBVisible: true, zoneBAppearance: nil, zoneATheme: .dark),
            .system
        )
        XCTAssertEqual(
            HostAppearancePolicy.resolvedBannerTheme(
                isZoneBVisible: true,
                zoneBAppearance: try StatusBarAppearance(style: .lightContent),
                zoneATheme: .light
            ),
            .dark
        )
    }
}
