import Foundation
#if canImport(JavaScriptCore)
import JavaScriptCore
#endif
import XCTest
@testable import ImpromptuIOSCore

private final class MockLiveActivityDriver: LiveActivityDriving, @unchecked Sendable {
    struct StartCall: Equatable, Sendable {
        let activityId: String
        let attributes: ImpromptuActivityAttributes
        let state: ImpromptuActivityAttributes.ContentState
        let staleDate: Date?
        let relevanceScore: Double
    }

    struct UpdateCall: Equatable, Sendable {
        let activityId: String
        let state: ImpromptuActivityAttributes.ContentState
        let staleDate: Date?
        let relevanceScore: Double
    }

    struct EndCall: Equatable, Sendable {
        let activityId: String
        let finalState: ImpromptuActivityAttributes.ContentState?
        let dismissal: LiveActivityDismissal
    }

    private let lock = NSLock()
    private var supportedValue: Bool
    private var enabledValue: Bool
    private var shouldFailStart: Bool
    private var nextSeq: Int = 1

    private(set) var starts: [StartCall] = []
    private(set) var updates: [UpdateCall] = []
    private(set) var ends: [EndCall] = []
    private(set) var staleSweepExclusions: [String?] = []

    init(supported: Bool = true, enabled: Bool = true, shouldFailStart: Bool = false) {
        self.supportedValue = supported
        self.enabledValue = enabled
        self.shouldFailStart = shouldFailStart
    }

    func setEnabled(_ value: Bool) {
        lock.lock()
        enabledValue = value
        lock.unlock()
    }

    func setShouldFailStart(_ value: Bool) {
        lock.lock()
        shouldFailStart = value
        lock.unlock()
    }

    func isSupported() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return supportedValue
    }

    func areActivitiesEnabled() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return enabledValue
    }

    func lastDeliveredState() -> ImpromptuActivityAttributes.ContentState? {
        withLock {
            updates.last?.state ?? starts.last?.state
        }
    }

    private func withLock<T>(_ body: () throws -> T) rethrows -> T {
        lock.lock()
        defer { lock.unlock() }
        return try body()
    }

    func start(
        attributes: ImpromptuActivityAttributes,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async throws -> String {
        try withLock {
            if shouldFailStart {
                throw LiveActivityError.startFailed("simulated request failure")
            }
            let id = "act-\(nextSeq)"
            nextSeq += 1
            starts.append(
                StartCall(
                    activityId: id,
                    attributes: attributes,
                    state: state,
                    staleDate: staleDate,
                    relevanceScore: relevanceScore
                )
            )
            return id
        }
    }

    @discardableResult
    func update(
        activityId: String,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async -> Bool {
        withLock {
            updates.append(
                UpdateCall(
                    activityId: activityId,
                    state: state,
                    staleDate: staleDate,
                    relevanceScore: relevanceScore
                )
            )
            return !dismissedIds.contains(activityId)
        }
    }

    private var dismissedIds: Set<String> = []

    func markExternallyDismissed(_ activityId: String) {
        withLock {
            _ = dismissedIds.insert(activityId)
        }
    }

    func end(
        activityId: String,
        finalState: ImpromptuActivityAttributes.ContentState?,
        dismissal: LiveActivityDismissal
    ) async {
        withLock {
            ends.append(EndCall(activityId: activityId, finalState: finalState, dismissal: dismissal))
        }
    }

    func endAllStale(excludingActivityId: String?) async {
        withLock {
            staleSweepExclusions.append(excludingActivityId)
        }
    }

    func snapshot() -> (starts: [StartCall], updates: [UpdateCall], ends: [EndCall], sweeps: [String?]) {
        lock.lock()
        defer { lock.unlock() }
        return (starts, updates, ends, staleSweepExclusions)
    }
}

private final class TestClock: @unchecked Sendable {
    private let lock = NSLock()
    private var epoch: TimeInterval
    private var mono: TimeInterval

    init(epoch: TimeInterval = 1_766_660_000, mono: TimeInterval = 100.0) {
        self.epoch = epoch
        self.mono = mono
    }

    func advance(_ seconds: TimeInterval) {
        lock.lock()
        epoch += seconds
        mono += seconds
        lock.unlock()
    }

    func nowDate() -> Date {
        lock.lock()
        defer { lock.unlock() }
        return Date(timeIntervalSince1970: epoch)
    }

    func nowMono() -> TimeInterval {
        lock.lock()
        defer { lock.unlock() }
        return mono
    }
}

final class LiveActivityTests: XCTestCase {
    private let validInstanceId = "550e8400-e29b-41d4-a716-446655440000"
    private let secondInstanceId = "6ba7b810-9dad-11d1-80b4-00c04fd430c8"

    // MARK: - Deep-link allowlist & fail-closed validation

    func testDeepLinkAllowlistsAllCanonicalViewsAndRoundTrips() throws {
        for view in LiveActivityView.allCases {
            let link = try LiveActivityDeepLink(
                target: .instance(validInstanceId),
                view: view,
                channel: "mobile-ios",
                thread: "post-000042"
            )
            let url = try XCTUnwrap(link.url)
            XCTAssertEqual(url.scheme, "impromptu")
            XCTAssertEqual(url.host, "open")
            let reparsed = try LiveActivityDeepLink.parse(url)
            XCTAssertEqual(reparsed, link)
            XCTAssertEqual(reparsed.target, .instance(validInstanceId))
            XCTAssertEqual(reparsed.view, view)
            XCTAssertEqual(reparsed.channel, "mobile-ios")
            XCTAssertEqual(reparsed.thread, "post-000042")
        }

        let demoLink = try LiveActivityDeepLink(target: .demo, view: .needsYou)
        XCTAssertEqual(demoLink.urlString, "impromptu://open?instance=demo&view=needs_you")
        let parsedDemo = try LiveActivityDeepLink.parse("IMPROMPTU://OPEN?instance=demo&view=needs_you")
        XCTAssertEqual(parsedDemo, demoLink)
        XCTAssertEqual(parsedDemo.target, .demo)
    }

    func testDeepLinkRejectsUntrustedSchemesRoutesComponentsAndSecrets() {
        let forbidden: [String] = [
            "",
            "https://evil.example/open?instance=demo&view=chat",
            "http://127.0.0.1:7700/?view=chat",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "file:///etc/passwd",
            "impromptu://pair?instance=demo&view=chat",
            "impromptu://evil.example/open?instance=demo&view=chat",
            "impromptu://user:secret@open?instance=demo&view=chat",
            "impromptu://open:8080?instance=demo&view=chat",
            "impromptu://open/extra?instance=demo&view=chat",
            "impromptu://open?instance=demo&view=chat#frag",
            "impromptu://open?instance=demo&view=admin",
            "impromptu://open?instance=demo&view=settings",
            "impromptu://open?instance=demo&view=../chat",
            "impromptu://open?instance=demo&view=",
            "impromptu://open?instance=demo",
            "impromptu://open?view=needs_you",
            "impromptu://open?instance=demo&view=chat&url=https://evil.example",
            "impromptu://open?instance=demo&view=chat&view=needs_you",
            "impromptu://open?instance=../etc&view=chat",
            "impromptu://open?instance=demo&view=chat&channel=../secret",
            "impromptu://open?instance=demo&view=chat&channel=.hidden",
            "impromptu://open?instance=demo&view=chat&thread=post/1",
            "impromptu://open?instance=demo&view=chat&thread=" + ["sk", "liveFixtureToken123456"].joined(separator: "-"),
            "impromptu://open?instance=demo&view=chat&channel=" + ["ghp", "1234567890abcdef"].joined(separator: "_"),
            "impromptu://open?instance=demo&view=chat&thread=" + ["imp", "pairingFixtureToken999"].joined(separator: "_"),
            "impromptu://open?instance=0123456789abcdef0123456789abcdef&view=chat",
            "impromptu://open?instance=demo&view=chat&thread=0123456789abcdef0123456789abcdef",
        ]
        for candidate in forbidden {
            XCTAssertThrowsError(
                try LiveActivityDeepLink.parse(candidate),
                "Expected deep link validator to reject: \(candidate)"
            )
        }

        // Oversized URL (> 256 UTF-8 bytes) fails closed.
        let longToken = String(repeating: "a", count: 64)
        let oversized = "impromptu://open?instance=\(longToken)&view=needs_you&channel=\(longToken)&thread=\(longToken)&extra=\(longToken)"
        XCTAssertThrowsError(try LiveActivityDeepLink.parse(oversized))
    }

    // MARK: - Lock Screen PII, credential, and private-path redaction

    func testLockScreenRedactorScrubsSecretsAuthHeadersURLsEmailsAndPaths() throws {
        // Assemble synthetic redaction fixtures at runtime so source scanners never flag fake tokens or paths.
        let jwt = ["eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiJ1c2VyLTEyMyJ9", "fixtureSig0123456789"].joined(separator: ".")
        let hex64 = String(repeating: "a1b2c3d4", count: 8)
        let apiToken = ["sk", "proj_FixtureOnlyTokenValue123456"].joined(separator: "-")
        let ghToken = ["ghp", String(repeating: "X", count: 30)].joined(separator: "_")
        let impToken = ["imp", "fixtureSessionCredential987654"].joined(separator: "_")
        let macRoot = ["", "Users", "alice"].joined(separator: "/")
        let linuxRoot = ["", "home", "dev"].joined(separator: "/")

        let cases: [(input: String, leakedFragments: [String])] = [
            ("Running request Authorization: Bearer \(apiToken) now", [apiToken, "Bearer"]),
            ("Header X-Imp-Token: fixtureHeaderVal99 failed", ["fixtureHeaderVal99", "X-Imp-Token"]),
            ("Cookie: imp_session=fixtureCookie99; theme=dark", ["fixtureCookie99", "Cookie:"]),
            ("Checking api_key=fixture_key_999 and password=\"fixturePw22\"", ["fixture_key_999", "fixturePw22"]),
            ("Minting \(jwt) for auth", ["eyJhbGci", "fixtureSig"]),
            ("Rotating \(ghToken) and \(impToken)", [ghToken, impToken]),
            ("Syncing https://alice:fixturePw@box.example.net:7700/api/events?token=xyz", ["fixturePw", "example.net", "token=xyz"]),
            ("Contact owner.name@example.org for approval", ["owner.name@example.org", "@example.org"]),
            ("Editing \(macRoot)/private-repo/src/auth.rs", [macRoot, "private-repo", "auth.rs"]),
            ("Reading \(linuxRoot)/work/keys/id_ed25519", [linuxRoot, "id_ed25519"]),
            ("Inspecting ~/projects/stealth/config.toml", ["~/projects", "stealth"]),
            ("Opening C:\\Users\\alice\\secrets\\prod.env", ["C:\\Users", "prod.env"]),
            ("Verifying digest \(hex64)", [hex64]),
        ]

        for (raw, leaks) in cases {
            let state = ImpromptuActivityAttributes.ContentState(
                phase: .running,
                runningAgents: 2,
                needsYouCount: 0,
                activeTasks: 1,
                headline: raw,
                activeForm: raw,
                deepLink: .fallback(instanceId: validInstanceId, isDemo: false, view: .tasks),
                updatedAtEpochSeconds: 1_766_660_000
            )
            for fragment in leaks {
                XCTAssertFalse(
                    state.headline.contains(fragment),
                    "Headline leaked '\(fragment)' from '\(raw)' -> '\(state.headline)'"
                )
                if let form = state.activeForm {
                    XCTAssertFalse(
                        form.contains(fragment),
                        "activeForm leaked '\(fragment)' from '\(raw)' -> '\(form)'"
                    )
                }
            }
        }

        // Pin compiled regex rule count so no pattern can silently fail open.
        XCTAssertEqual(LiveActivityRedactor.compiledRuleCount, LiveActivityRedactor.expectedRuleCount)
        XCTAssertGreaterThanOrEqual(LiveActivityRedactor.compiledRuleCount, 17)

        // R2 regressions: imp_ui_auth cookie, chained Cookie/Set-Cookie headers, Digest/Negotiate/NTLM auth,
        // impromptu://pair pairing URI codes, and double-slash network/share paths.
        let r2CookieVal = ["fixture", "Val987"].joined()
        let r2Cases: [(String, [String])] = [
            ("Session imp_ui_auth=\(r2CookieVal) active", ["imp_ui_auth", r2CookieVal]),
            ("Authorization: Negotiate TlRMTVNTUAABAAA", ["Negotiate", "TlRMTVNTUAABAAA"]),
            ("Authorization: NTLM TlRMTVNTUAADAAA", ["NTLM", "TlRMTVNTUAADAAA"]),
            (
                "Authorization: Digest username=\"al\\\"ice\", response=\"\(r2CookieVal)\"",
                ["al\\\"ice", r2CookieVal, "response="]
            ),
            ("Cookie: theme=dark; imp_ui_auth=\(r2CookieVal)", ["imp_ui_auth", r2CookieVal, "theme=dark"]),
            ("Cookie: theme=dark; sid=\(r2CookieVal) failed", ["sid=", r2CookieVal, "theme=dark"]),
            (
                "Set-Cookie: imp_ui_auth=\(r2CookieVal); Expires=Fri, 25 Dec 2026 15:00:00 GMT; Path=/; HttpOnly; Secure",
                ["imp_ui_auth", r2CookieVal, "HttpOnly"]
            ),
            (
                #"Authorization: Digest username="alice", realm="imp", response="deadbeef1234""#,
                ["alice", "deadbeef1234", "response="]
            ),
            (
                "Pair via impromptu://pair?v=1&url=https%3A%2F%2Fbox.local&code=ABCD-EFGH",
                ["impromptu://", "box.local", "ABCD-EFGH"]
            ),
            (
                "Editing " + "//server/share/repo/main.rs",
                ["//server", "share/repo", "main.rs"]
            ),
        ]
        for (raw, leaks) in r2Cases {
            let cleaned = LiveActivityRedactor.sanitizeOptional(raw, maxLength: 96) ?? ""
            for fragment in leaks {
                XCTAssertFalse(
                    cleaned.contains(fragment),
                    "R2 redactor leaked '\(fragment)' from '\(raw)' -> '\(cleaned)'"
                )
            }
        }

        // Plain English "Basic <word>" stays intact while real Basic base64 credentials redact.
        XCTAssertEqual(
            LiveActivityRedactor.sanitizeOptional("Basic layout update for sidebar", maxLength: 80),
            "Basic layout update for sidebar"
        )
        let basicB64 = Data("demo:check".utf8).base64EncodedString()
        XCTAssertEqual(
            LiveActivityRedactor.sanitizeOptional("Header Basic \(basicB64) sent", maxLength: 80),
            "Header [redacted] sent"
        )

        // Adversarial combining-mark grapheme cluster is scalar-bounded before regex evaluation.
        let combiningBomb = "Running a" + String(repeating: "\u{0301}", count: 2_048) + " step"
        let bounded = LiveActivityRedactor.sanitizeOptional(combiningBomb, maxLength: 80)
        XCTAssertNotNil(bounded)
        XCTAssertLessThanOrEqual(bounded?.unicodeScalars.count ?? 0, ImpromptuLiveActivityLimits.maxRawInputLength)

        // Singular fallback headline when phase == .needsYou even if needsYouCount == 0.
        XCTAssertEqual(
            LiveActivityPhase.needsYou.defaultHeadline(runningAgents: 0, needsYouCount: 0, activeTasks: 0),
            "1 item needs your input"
        )

        // Sanitizing Decodable guards against untrusted/remote payloads bypassing ContentState.init.
        let untrustedStateJSON = Data("""
        {
          "phase": "running",
          "runningAgents": 999999,
          "needsYouCount": -5,
          "activeTasks": 2,
          "headline": "Sync imp_ui_auth=\(r2CookieVal)",
          "activeForm": "Editing //server/share/repo/lib.rs",
          "progressPermille": 1500,
          "deepLink": "https://evil.example/phish",
          "updatedAtEpochSeconds": -10
        }
        """.utf8)
        let decoded = try JSONDecoder().decode(ImpromptuActivityAttributes.ContentState.self, from: untrustedStateJSON)
        XCTAssertEqual(decoded.runningAgents, ImpromptuLiveActivityLimits.maxBadgeCount)
        XCTAssertEqual(decoded.needsYouCount, 0)
        XCTAssertEqual(decoded.progressPermille, 1_000)
        XCTAssertEqual(decoded.updatedAtEpochSeconds, 0)
        XCTAssertFalse(decoded.headline.contains(r2CookieVal))
        XCTAssertFalse((decoded.activeForm ?? "").contains("share/repo"))
        XCTAssertEqual(decoded.deepLink, "impromptu://open?instance=workspace&view=tasks")
    }

    func testFullyRedactedFieldsFallBackToStructuredSummaryAndRespect4KiBBudget() throws {
        let pureSecret = "Authorization: Bearer " + ["sk", "onlyFixtureValue1234567890"].joined(separator: "-")
        let privateWorkspacePath = ["", "Users", "alice", "private-monorepo"].joined(separator: "/")
        let attrs = ImpromptuActivityAttributes(
            instanceId: validInstanceId,
            workspaceLabel: privateWorkspacePath,
            isDemo: false
        )
        XCTAssertEqual(attrs.workspaceLabel, ImpromptuLiveActivityLimits.defaultWorkspaceLabel)

        let state = ImpromptuActivityAttributes.ContentState(
            phase: .needsYou,
            runningAgents: 2,
            needsYouCount: 3,
            activeTasks: 4,
            headline: pureSecret,
            activeForm: pureSecret,
            progressPermille: 500,
            deepLink: .fallback(instanceId: validInstanceId, isDemo: false, view: .needsYou),
            updatedAtEpochSeconds: 1_766_660_123
        )
        XCTAssertEqual(state.headline, "3 items need your input")
        XCTAssertNil(state.activeForm)
        XCTAssertFalse(state.headline.contains("[redacted]"))

        // Strip ANSI escapes, zero-width/bidi controls, newlines, and enforce strict caps & 4 KiB budget.
        let hugeWorkspace = "\u{001B}[31m\u{202E}" + String(repeating: "Workspace ", count: 200)
        let hugeHeadline = String(repeating: "Compiling verification shard\n", count: 300)
        let hugeActiveForm = String(repeating: "Running unit tests\t", count: 300)

        let cappedAttrs = ImpromptuActivityAttributes(
            instanceId: validInstanceId,
            workspaceLabel: hugeWorkspace,
            isDemo: false
        )
        let cappedState = ImpromptuActivityAttributes.ContentState(
            phase: .running,
            runningAgents: 999_999,
            needsYouCount: -5,
            activeTasks: 120,
            headline: hugeHeadline,
            activeForm: hugeActiveForm,
            progressPermille: 1_500,
            deepLink: .fallback(instanceId: validInstanceId, isDemo: false, view: .tasks),
            updatedAtEpochSeconds: 1_766_660_500
        )
        XCTAssertLessThanOrEqual(cappedAttrs.workspaceLabel.count, ImpromptuLiveActivityLimits.maxWorkspaceLabelLength)
        XCTAssertFalse(cappedAttrs.workspaceLabel.contains("\u{001B}"))
        XCTAssertFalse(cappedAttrs.workspaceLabel.contains("\u{202E}"))
        XCTAssertLessThanOrEqual(cappedState.headline.count, ImpromptuLiveActivityLimits.maxHeadlineLength)
        XCTAssertFalse(cappedState.headline.contains("\n"))
        XCTAssertLessThanOrEqual(cappedState.activeForm?.count ?? 0, ImpromptuLiveActivityLimits.maxActiveFormLength)
        XCTAssertEqual(cappedState.runningAgents, ImpromptuLiveActivityLimits.maxBadgeCount)
        XCTAssertEqual(cappedState.needsYouCount, 0)
        XCTAssertEqual(cappedState.compactCountText, "99+")
        XCTAssertEqual(cappedState.progressPermille, 1_000)
        XCTAssertEqual(cappedState.progressFraction, 1.0)
        XCTAssertLessThanOrEqual(
            try cappedAttrs.encodedPayloadByteCount(with: cappedState),
            ImpromptuLiveActivityLimits.maxActivityPayloadBytes
        )
    }

    // MARK: - chrome_summary projection & state transitions

    func testChromeSummaryDecodesSnakeAndCamelPayloadsAndInfersPhaseAndView() throws {
        let runningFrame = try JSONValue.parse(data: Data("""
        {
          "waiting_count": 2,
          "waiting_for_me_count": 0,
          "open_approvals": 0,
          "active_tasks": 3,
          "agents_counts": { "working": 4, "idle": 2, "waiting": 0 },
          "tasks": { "done": 3, "total": 6 },
          "extras": { "flywheel_needs_you": 0, "diff_attention": 1 }
        }
        """.utf8))
        let runningSnap = try ChromeSummarySnapshot.fromChromeSummaryJSON(
            runningFrame,
            headline: "Shipping Live Activities",
            activeForm: "Running ImpromptuIOSCoreTests"
        )
        XCTAssertEqual(runningSnap.phase, .running)
        XCTAssertEqual(runningSnap.runningAgents, 4)
        XCTAssertEqual(runningSnap.needsYouCount, 0)
        XCTAssertEqual(runningSnap.activeTasks, 3)
        XCTAssertEqual(runningSnap.progressPermille, 500)
        XCTAssertTrue(runningSnap.shouldAutoStart)
        let runningState = runningSnap.makeContentState(
            instanceId: validInstanceId,
            isDemo: false,
            updatedAtEpochSeconds: 1_766_660_000
        )
        XCTAssertEqual(runningState.targetView, .tasks)
        XCTAssertEqual(runningState.primaryActionLabel, "Open Tasks")
        XCTAssertEqual(runningState.compactCountText, "4")

        let needsYouFrame = try JSONValue.parse(data: Data("""
        {
          "waitingForMeCount": 1,
          "openApprovals": 2,
          "activeTasks": 3,
          "extras": {
            "agentsCounts": { "working": 4 },
            "flywheelNeedsYou": 1
          }
        }
        """.utf8))
        let needsYouSnap = try ChromeSummarySnapshot.fromChromeSummaryJSON(needsYouFrame)
        XCTAssertEqual(needsYouSnap.phase, .needsYou)
        XCTAssertEqual(needsYouSnap.needsYouCount, 4)
        let needsYouState = needsYouSnap.makeContentState(
            instanceId: validInstanceId,
            isDemo: false,
            updatedAtEpochSeconds: 1_766_660_010
        )
        XCTAssertEqual(needsYouState.targetView, .needsYou)
        XCTAssertEqual(needsYouState.primaryActionLabel, "Review Needs You")
        XCTAssertGreaterThan(needsYouState.relevanceScore, runningState.relevanceScore)
        XCTAssertTrue(needsYouState.isUrgentEscalation(from: runningState))

        let flywheelOnlyFrame = try JSONValue.parse(data: Data("""
        {
          "waiting_for_me_count": 0,
          "open_approvals": 0,
          "active_tasks": 0,
          "extras": { "flywheel_needs_you": 2 }
        }
        """.utf8))
        let flywheelSnap = try ChromeSummarySnapshot.fromChromeSummaryJSON(flywheelOnlyFrame)
        XCTAssertEqual(flywheelSnap.phase, .needsYou)
        XCTAssertEqual(flywheelSnap.viewOverride, .flywheel)

        let negativeFrame = try JSONValue.parse(data: Data(#"{"active_tasks": -1}"#.utf8))
        XCTAssertThrowsError(try ChromeSummarySnapshot.fromChromeSummaryJSON(negativeFrame))
    }

    // MARK: - Coordinator deduplication, throttling, urgent escalation, and teardown

    func testCoordinatorLifecycleDeduplicatesThrottlesEscalatesAndCleansUp() async {
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )

        await coordinator.reconcileOnLaunch()
        XCTAssertEqual(driver.snapshot().sweeps, [nil])

        // Idle snapshot does not auto-start a Live Activity.
        let idle = await coordinator.sync(
            snapshot: ChromeSummarySnapshot(runningAgents: 0, needsYouCount: 0, activeTasks: 0),
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertFalse(idle.active)
        XCTAssertEqual(driver.snapshot().starts.count, 0)

        // Running snapshot starts activity #1.
        let firstSnap = ChromeSummarySnapshot(
            runningAgents: 2,
            needsYouCount: 0,
            activeTasks: 1,
            headline: "Building index",
            activeForm: "Scanning crates",
            progressPermille: 250
        )
        let started = await coordinator.sync(
            snapshot: firstSnap,
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertTrue(started.active)
        XCTAssertEqual(started.phase, .running)
        XCTAssertEqual(started.runningAgents, 2)
        XCTAssertFalse(started.throttled)
        XCTAssertFalse(started.deduplicated)
        XCTAssertEqual(driver.snapshot().starts.count, 1)

        // Identical semantic state 10s later is deduplicated (even though updatedAtEpochSeconds moved).
        clock.advance(10.0)
        let dup = await coordinator.sync(
            snapshot: firstSnap,
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertTrue(dup.deduplicated)
        XCTAssertFalse(dup.throttled)
        XCTAssertEqual(driver.snapshot().updates.count, 0)

        // Distinct routine update deploys immediately because 10s >= 5s budget window.
        let secondSnap = ChromeSummarySnapshot(
            runningAgents: 3,
            needsYouCount: 0,
            activeTasks: 2,
            headline: "Running tests",
            activeForm: "Suite 2 of 4",
            progressPermille: 500
        )
        let updated = await coordinator.sync(
            snapshot: secondSnap,
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertFalse(updated.throttled)
        XCTAssertEqual(driver.snapshot().updates.count, 1)

        // Routine update 1.0s later is throttled and coalesced.
        clock.advance(1.0)
        let throttled = await coordinator.sync(
            snapshot: ChromeSummarySnapshot(
                runningAgents: 4,
                needsYouCount: 0,
                activeTasks: 2,
                headline: "Running tests",
                activeForm: "Suite 3 of 4",
                progressPermille: 750
            ),
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertTrue(throttled.throttled)
        XCTAssertEqual(driver.snapshot().updates.count, 1)
        let delay = await coordinator.pendingFlushDelaySeconds()
        XCTAssertNotNil(delay)
        XCTAssertEqual(delay ?? -1, 4.0, accuracy: 0.001)

        // Urgent Needs-You escalation at 2.0s elapsed bypasses 5s routine window (>= 1.5s urgent window).
        clock.advance(1.0)
        let urgent = await coordinator.sync(
            snapshot: ChromeSummarySnapshot(
                runningAgents: 2,
                needsYouCount: 1,
                activeTasks: 2,
                headline: "Approve deploy",
                progressPermille: 800
            ),
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertFalse(urgent.throttled)
        XCTAssertEqual(urgent.phase, .needsYou)
        XCTAssertEqual(urgent.needsYouCount, 1)
        XCTAssertEqual(driver.snapshot().updates.count, 2)
        let pendingAfterUrgent = await coordinator.pendingFlushDelaySeconds()
        XCTAssertNil(pendingAfterUrgent)

        // Throttled update flushed once the 5s window elapses.
        clock.advance(1.0)
        let queued = await coordinator.sync(
            snapshot: ChromeSummarySnapshot(
                runningAgents: 1,
                needsYouCount: 0,
                activeTasks: 1,
                headline: "Finishing verification",
                progressPermille: 950
            ),
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertTrue(queued.throttled)
        XCTAssertEqual(driver.snapshot().updates.count, 2)

        clock.advance(4.1)
        let flushed = await coordinator.flushPending()
        XCTAssertTrue(flushed.active)
        XCTAssertFalse(flushed.throttled)
        XCTAssertEqual(flushed.phase, .running)
        XCTAssertEqual(driver.snapshot().updates.count, 3)

        // Switching to another paired server ends activity #1 immediately and starts activity #2.
        let switched = await coordinator.sync(
            snapshot: ChromeSummarySnapshot(runningAgents: 1, needsYouCount: 0, activeTasks: 1),
            instanceId: secondInstanceId,
            workspaceLabel: "Workstation"
        )
        XCTAssertTrue(switched.active)
        XCTAssertEqual(driver.snapshot().starts.count, 2)
        XCTAssertEqual(driver.snapshot().ends.count, 1)
        XCTAssertEqual(driver.snapshot().ends.first?.activityId, "act-1")
        XCTAssertEqual(driver.snapshot().ends.first?.dismissal, .immediate)

        // Push-token hook deduplicates identical tokens; disconnect for another instance leaves
        // secondInstanceId active, while matching disconnect tears it down immediately.
        final class TokenBox: @unchecked Sendable {
            private let lock = NSLock()
            var observed: [(String, String)] = []
            func append(_ inst: String, _ hex: String) {
                lock.lock()
                observed.append((inst, hex))
                lock.unlock()
            }
        }
        let tokenBox = TokenBox()
        await coordinator.setPushTokenObserver { inst, hex in
            tokenBox.append(inst, hex)
        }
        await coordinator.recordPushToken(Data([0xDE, 0xAD, 0xBE, 0xEF]), forInstanceId: secondInstanceId)
        await coordinator.recordPushToken(Data([0xDE, 0xAD, 0xBE, 0xEF]), forInstanceId: secondInstanceId)
        XCTAssertEqual(tokenBox.observed.count, 1)
        XCTAssertEqual(tokenBox.observed.first?.0, secondInstanceId)
        XCTAssertEqual(tokenBox.observed.first?.1, "deadbeef")

        await coordinator.endForDisconnect(instanceId: validInstanceId)
        XCTAssertEqual(driver.snapshot().ends.count, 1)

        await coordinator.endForDisconnect(instanceId: secondInstanceId)
        XCTAssertEqual(driver.snapshot().ends.count, 2)
        XCTAssertEqual(driver.snapshot().ends.last?.activityId, "act-2")
        XCTAssertEqual(driver.snapshot().ends.last?.dismissal, .immediate)

        // Re-recording the same token after disconnect fires again because disconnect purged cached tokens.
        await coordinator.recordPushToken(Data([0xDE, 0xAD, 0xBE, 0xEF]), forInstanceId: secondInstanceId)
        XCTAssertEqual(tokenBox.observed.count, 2)
    }

    func testCompletedRunRetainsFinalSummaryBeforeAutoDismissal() async {
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )

        _ = await coordinator.sync(
            snapshot: ChromeSummarySnapshot(runningAgents: 1, needsYouCount: 0, activeTasks: 1),
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        let ended = await coordinator.end(instanceId: validInstanceId, reason: .completed)
        XCTAssertFalse(ended.active)
        let endCall = driver.snapshot().ends.last
        XCTAssertEqual(
            endCall?.dismissal,
            .afterSeconds(ImpromptuLiveActivityLimits.completedDismissAfterSeconds)
        )
        XCTAssertEqual(endCall?.finalState?.phase, .completed)
        XCTAssertEqual(endCall?.finalState?.runningAgents, 0)
        XCTAssertEqual(endCall?.finalState?.needsYouCount, 0)
    }

    // MARK: - Demo Mode local Dynamic Island simulation lifecycle

    func testDemoSimulationCyclesThroughRunningNeedsYouDiffAndCompletedThenStops() async throws {
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )

        let s0 = await coordinator.startDemo(workspaceLabel: "Sudoku Demo")
        XCTAssertTrue(s0.active)
        XCTAssertTrue(s0.isDemo)
        XCTAssertEqual(s0.demoStepIndex, 0)
        XCTAssertEqual(s0.phase, .running)
        XCTAssertEqual(s0.runningAgents, 3)
        let initialStart = try XCTUnwrap(driver.snapshot().starts.first)
        XCTAssertTrue(initialStart.attributes.isDemo)
        XCTAssertEqual(initialStart.attributes.instanceId, "demo")
        XCTAssertEqual(initialStart.state.deepLink, "impromptu://open?instance=demo&view=tasks")

        // Direct user taps on stepDemo advance immediately even within 1s (bypasses background throttle).
        let s1 = await coordinator.stepDemo()
        XCTAssertEqual(s1.demoStepIndex, 1)
        XCTAssertEqual(s1.phase, .needsYou)
        XCTAssertEqual(s1.needsYouCount, 1)
        XCTAssertEqual(
            driver.snapshot().updates.last?.state.deepLink,
            "impromptu://open?instance=demo&view=needs_you&channel=sudoku"
        )

        let s2 = await coordinator.stepDemo()
        XCTAssertEqual(s2.demoStepIndex, 2)
        XCTAssertEqual(s2.phase, .running)
        XCTAssertEqual(
            driver.snapshot().updates.last?.state.deepLink,
            "impromptu://open?instance=demo&view=diff"
        )

        let s3 = await coordinator.stepDemo()
        XCTAssertEqual(s3.demoStepIndex, 3)
        XCTAssertEqual(s3.phase, .completed)
        XCTAssertEqual(driver.snapshot().updates.last?.state.progressPermille, 1_000)

        // Wraps cleanly back to step 0 when tapped again.
        let wrapped = await coordinator.stepDemo()
        XCTAssertEqual(wrapped.demoStepIndex, 0)
        XCTAssertEqual(wrapped.phase, .running)

        // Every Demo frame fits well inside ActivityKit's 4 KiB payload ceiling.
        for update in driver.snapshot().updates {
            let bytes = try initialStart.attributes.encodedPayloadByteCount(with: update.state)
            XCTAssertLessThanOrEqual(bytes, ImpromptuLiveActivityLimits.maxActivityPayloadBytes)
            XCTAssertNotNil(update.state.validatedDeepLinkURL)
        }

        let stopped = await coordinator.stopDemo()
        XCTAssertFalse(stopped.active)
        XCTAssertFalse(stopped.isDemo)
        XCTAssertEqual(driver.snapshot().ends.count, 1)
        XCTAssertEqual(driver.snapshot().ends.last?.dismissal, .immediate)
    }

    // MARK: - Graceful no-op when disabled or unsupported

    func testGracefulNoOpWhenActivitiesDisabledUnsupportedOrRevokedMidSession() async {
        // Case 1: Supported hardware/OS, user disabled Live Activities in iOS Settings.
        let disabledDriver = MockLiveActivityDriver(supported: true, enabled: false)
        let disabledCoord = LiveActivityCoordinator(driver: disabledDriver)

        let syncStatus = await disabledCoord.sync(
            snapshot: ChromeSummarySnapshot(runningAgents: 3, needsYouCount: 2, activeTasks: 4),
            instanceId: validInstanceId,
            workspaceLabel: "Homelab"
        )
        XCTAssertEqual(syncStatus, LiveActivityStatus(supported: true, enabled: false, active: false))

        let demoStatus = await disabledCoord.startDemo()
        XCTAssertEqual(demoStatus, LiveActivityStatus(supported: true, enabled: false, active: false))
        let stepStatus = await disabledCoord.stepDemo()
        XCTAssertEqual(stepStatus, LiveActivityStatus(supported: true, enabled: false, active: false))
        XCTAssertEqual(disabledDriver.snapshot().starts.count, 0)
        XCTAssertEqual(disabledDriver.snapshot().updates.count, 0)

        // Case 2: Unsupported OS/platform (< iOS 16.2 / non-ActivityKit host).
        let unsupportedDriver = MockLiveActivityDriver(supported: false, enabled: false)
        let unsupportedCoord = LiveActivityCoordinator(driver: unsupportedDriver)
        let unsupportedStatus = await unsupportedCoord.startDemo()
        XCTAssertEqual(unsupportedStatus, LiveActivityStatus(supported: false, enabled: false, active: false))
        XCTAssertEqual(unsupportedDriver.snapshot().starts.count, 0)

        // Case 3: Enabled at start, then revoked in Settings mid-session -> active session dismissed cleanly.
        let revocableDriver = MockLiveActivityDriver(supported: true, enabled: true)
        let revocableCoord = LiveActivityCoordinator(driver: revocableDriver)
        let active = await revocableCoord.startDemo()
        XCTAssertTrue(active.active)

        revocableDriver.setEnabled(false)
        let revoked = await revocableCoord.handleAuthorizationChanged(enabled: false)
        XCTAssertEqual(revoked, LiveActivityStatus(supported: true, enabled: false, active: false))
        XCTAssertEqual(revocableDriver.snapshot().ends.count, 1)
        XCTAssertEqual(revocableDriver.snapshot().ends.last?.dismissal, .immediate)

        // Case 4: Activity.request throws (e.g. background start denied) -> clean inactive status, no crash.
        let failingDriver = MockLiveActivityDriver(supported: true, enabled: true, shouldFailStart: true)
        let failingCoord = LiveActivityCoordinator(driver: failingDriver)
        let failed = await failingCoord.startDemo()
        XCTAssertEqual(failed, LiveActivityStatus(supported: true, enabled: true, active: false))
    }

    // MARK: - Capability-gated live_activity.v1 ImpHost bridge contract

    func testBridgeContractEnforcesCapabilityGateDemoIsolationAndStrictSchema() async throws {
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )

        // Canonical capability advertisement + unsupported stripping.
        XCTAssertTrue(ImpromptuConstants.impHostCapabilities.contains("live_activity.v1"))
        XCTAssertTrue(ImpromptuConstants.impHostDemoCapabilities.contains("live_activity.v1"))
        XCTAssertEqual(
            LiveActivityBridgeContract.capabilities(base: ["haptics.v1"], isSupported: false),
            ["haptics.v1"]
        )
        XCTAssertEqual(
            LiveActivityBridgeContract.capabilities(
                base: ImpromptuConstants.impHostCapabilities,
                isSupported: false
            ).contains("live_activity.v1"),
            false
        )
        XCTAssertEqual(
            LiveActivityBridgeContract.capabilities(base: ["haptics.v1"], isSupported: true),
            ["haptics.v1", "live_activity.v1"]
        )
        XCTAssertEqual(
            LiveActivityBridgeContract.capabilities(
                base: ImpromptuConstants.impHostDemoCapabilities,
                isSupported: true
            ),
            ImpromptuConstants.impHostDemoCapabilities
        )
        XCTAssertTrue(
            LiveActivityBridgeContract.makeHostPropertySnippet(isDemoContext: true).contains("startDemo:")
        )
        let liveSnippet = LiveActivityBridgeContract.makeHostPropertySnippet(isDemoContext: false)
        XCTAssertTrue(liveSnippet.hasPrefix("liveActivity: freeze({"))
        XCTAssertTrue(liveSnippet.contains("call('liveActivity.getStatus', {})"))
        XCTAssertTrue(liveSnippet.contains("call('liveActivity.sync', payload || {})"))
        XCTAssertTrue(liveSnippet.contains("call('liveActivity.end', opts || {})"))
        XCTAssertFalse(liveSnippet.contains("startDemo"))
        // Verify ImpHostScripts.makeBootstrapScript directly splices the frozen liveActivity surface
        // before Object.freeze when live_activity.v1 is enabled, and omits it when disabled.
        let pairedURL = try NormalizedServerURL.parse("https://impromptu.example")
        let disabledCaps = LiveActivityBridgeContract.capabilities(
            base: ImpromptuConstants.impHostCapabilities,
            isSupported: false
        )
        let disabledBootstrap = ImpHostScripts.makeBootstrapScript(
            pairedServer: pairedURL,
            eventChannel: "impHostEvent",
            eventToken: "evt_fixture_token",
            initialInsets: .zero,
            enableOfflineBootGuard: false,
            capabilities: disabledCaps
        )
        XCTAssertFalse(disabledBootstrap.contains("\"live_activity.v1\""))
        XCTAssertFalse(disabledBootstrap.contains("liveActivity: freeze({"))

        #if canImport(JavaScriptCore)
        for isDemo in [false, true] {
            let caps = isDemo
                ? ImpromptuConstants.impHostDemoCapabilities
                : ImpromptuConstants.impHostCapabilities
            let bootstrap = ImpHostScripts.makeBootstrapScript(
                pairedServer: pairedURL,
                eventChannel: "impHostEvent",
                eventToken: "evt_fixture_token",
                initialInsets: .zero,
                enableOfflineBootGuard: false,
                capabilities: caps,
                isDemoContext: isDemo
            )
            XCTAssertTrue(bootstrap.contains("const host = freeze({"))
            XCTAssertTrue(bootstrap.contains("\"live_activity.v1\""))
            XCTAssertTrue(bootstrap.contains("liveActivity: freeze({"))
            let ctx = try XCTUnwrap(JSContext())
            _ = ctx.evaluateScript("""
            var __posted = [];
            function EventTarget() {}
            EventTarget.prototype.addEventListener = function() {};
            EventTarget.prototype.removeEventListener = function() {};
            var document = { addEventListener: function() {}, readyState: 'complete' };
            var window = {
              location: { origin: 'https://impromptu.example', pathname: '/', href: 'https://impromptu.example/' },
              addEventListener: function() {},
              removeEventListener: function() {},
              webkit: { messageHandlers: { impHost: { postMessage: function(msg) {
                __posted.push(msg);
                return Promise.resolve({ supported: true, enabled: true, active: false });
              } } } }
            };
            window.top = window;
            window.self = window;
            """)
            _ = ctx.evaluateScript(bootstrap)
            XCTAssertNil(ctx.exception, "Bootstrap JS threw: \(String(describing: ctx.exception))")
            XCTAssertEqual(
                ctx.evaluateScript("Object.isFrozen(window.ImpHost) && Object.isFrozen(window.ImpHost.liveActivity)")?.toBool(),
                true
            )
            XCTAssertEqual(
                ctx.evaluateScript("(function(){ 'use strict'; try { window.ImpHost.liveActivity = 1; return false; } catch (_) { return true; } })()")?.toBool(),
                true
            )
            XCTAssertEqual(
                ctx.evaluateScript("(function(){ 'use strict'; try { window.ImpHost.liveActivity.sync = 1; return false; } catch (_) { return true; } })()")?.toBool(),
                true
            )
            XCTAssertEqual(ctx.evaluateScript("window.ImpHost.capabilities.has('live_activity.v1')")?.toBool(), true)
            XCTAssertEqual(ctx.evaluateScript("typeof window.ImpHost.liveActivity.startDemo === 'function'")?.toBool(), isDemo)
            XCTAssertEqual(ctx.evaluateScript("typeof window.ImpHost.liveActivity.stepDemo === 'function'")?.toBool(), isDemo)
            XCTAssertEqual(ctx.evaluateScript("typeof window.ImpHost.liveActivity.stopDemo === 'function'")?.toBool(), isDemo)
            _ = ctx.evaluateScript("window.ImpHost.liveActivity.getStatus(); window.ImpHost.liveActivity.sync({ runningAgents: 2 }); window.ImpHost.liveActivity.end({ reason: 'user' });")
            if isDemo {
                _ = ctx.evaluateScript("window.ImpHost.liveActivity.startDemo({ workspaceLabel: 'Sudoku Demo' }); window.ImpHost.liveActivity.stepDemo(); window.ImpHost.liveActivity.stopDemo();")
            }
            XCTAssertNil(ctx.exception)
            let expectedOps = isDemo
                ? "liveActivity.getStatus,liveActivity.sync,liveActivity.end,liveActivity.startDemo,liveActivity.stepDemo,liveActivity.stopDemo"
                : "liveActivity.getStatus,liveActivity.sync,liveActivity.end"
            XCTAssertEqual(
                ctx.evaluateScript("__posted.map(function(m) { return m.op; }).join(',')")?.toString(),
                expectedOps
            )
        }

        // Disabled bootstrap omits window.ImpHost.liveActivity altogether.
        let disabledCtx = try XCTUnwrap(JSContext())
        _ = disabledCtx.evaluateScript("""
        function EventTarget() {}
        EventTarget.prototype.addEventListener = function() {};
        EventTarget.prototype.removeEventListener = function() {};
        var document = { addEventListener: function() {}, readyState: 'complete' };
        var window = {
          location: { origin: 'https://impromptu.example', pathname: '/', href: 'https://impromptu.example/' },
          addEventListener: function() {},
          removeEventListener: function() {},
          webkit: { messageHandlers: { impHost: { postMessage: function() { return Promise.resolve({}); } } } }
        };
        window.top = window;
        window.self = window;
        """)
        _ = disabledCtx.evaluateScript(disabledBootstrap)
        XCTAssertNil(disabledCtx.exception)
        XCTAssertEqual(disabledCtx.evaluateScript("Object.isFrozen(window.ImpHost)")?.toBool(), true)
        XCTAssertEqual(disabledCtx.evaluateScript("window.ImpHost.capabilities.has('live_activity.v1')")?.toBool(), false)
        XCTAssertEqual(disabledCtx.evaluateScript("typeof window.ImpHost.liveActivity")?.toString(), "undefined")
        #endif
        XCTAssertFalse(LiveActivityBridgeOp.getStatus.cancelsDemoAutoCycle)
        XCTAssertFalse(LiveActivityBridgeOp.stepDemo.cancelsDemoAutoCycle)
        for op in [LiveActivityBridgeOp.sync, .end, .startDemo, .stopDemo] {
            XCTAssertTrue(op.cancelsDemoAutoCycle, "\(op.rawValue) must cancel demo auto-cycle")
        }

        // Fails closed when live_activity.v1 is not enabled.
        let statusEnv = try BridgeEnvelope.parse(
            data: Data(#"{"v":1,"id":"1","op":"liveActivity.getStatus","args":{}}"#.utf8)
        )
        XCTAssertTrue(LiveActivityBridgeRequest.handles(statusEnv))
        await XCTAssertThrowsErrorAsync {
            _ = try await coordinator.handleBridgeEnvelope(
                statusEnv,
                instanceId: self.validInstanceId,
                defaultWorkspaceLabel: "Homelab",
                isDemoContext: false,
                capabilityEnabled: false
            )
        }

        // Cross-instance handle keys are rejected across all ops.
        let crossInstanceEnv = try BridgeEnvelope.parse(
            data: Data(#"{"v":1,"id":"2","op":"liveActivity.sync","args":{"instanceId":"other","runningAgents":1}}"#.utf8)
        )
        XCTAssertThrowsError(
            try LiveActivityBridgeRequest.decode(crossInstanceEnv, capabilityEnabled: true, isDemoContext: false)
        ) { err in
            XCTAssertEqual(err as? BridgeError, .crossInstanceHandleForbidden("instanceId"))
        }

        // Unknown keys and disallowed route views fail closed.
        let unknownKeyEnv = try BridgeEnvelope.parse(
            data: Data(#"{"v":1,"id":"3","op":"liveActivity.sync","args":{"runningAgents":1,"rawToken":"abc"}}"#.utf8)
        )
        XCTAssertThrowsError(
            try LiveActivityBridgeRequest.decode(unknownKeyEnv, capabilityEnabled: true, isDemoContext: false)
        )

        let badRouteEnv = try BridgeEnvelope.parse(
            data: Data(#"{"v":1,"id":"4","op":"liveActivity.sync","args":{"runningAgents":1,"route":{"view":"exec"}}}"#.utf8)
        )
        XCTAssertThrowsError(
            try LiveActivityBridgeRequest.decode(badRouteEnv, capabilityEnabled: true, isDemoContext: false)
        )

        // Demo simulation ops are rejected on non-Demo paired servers, allowed in Demo Mode.
        let startDemoEnv = try BridgeEnvelope.parse(
            data: Data(#"{"v":1,"id":"5","op":"liveActivity.startDemo","args":{"workspaceLabel":"Sudoku Demo"}}"#.utf8)
        )
        XCTAssertThrowsError(
            try LiveActivityBridgeRequest.decode(startDemoEnv, capabilityEnabled: true, isDemoContext: false)
        )
        let demoResp = try await coordinator.handleBridgeEnvelope(
            startDemoEnv,
            instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
            defaultWorkspaceLabel: "Sudoku Demo",
            isDemoContext: true,
            capabilityEnabled: true
        )
        XCTAssertEqual(demoResp.objectValue?["active"], JSONValue.bool(true))
        XCTAssertEqual(demoResp.objectValue?["isDemo"], JSONValue.bool(true))
        XCTAssertEqual(demoResp.objectValue?["demoStep"], JSONValue.int(0))

        // Valid paired liveActivity.sync via chromeSummary + redaction + endWhenIdle teardown.
        let macFixtureRoot = ["", "Users", "alice"].joined(separator: "/")
        let bearerFixture = ["sk", "fixtureValue1234567890"].joined(separator: "-")
        let syncEnv = try BridgeEnvelope.parse(
            data: Data("""
            {
              "v": 1,
              "id": "6",
              "op": "liveActivity.sync",
              "args": {
                "chromeSummary": {
                  "waiting_for_me_count": 1,
                  "open_approvals": 0,
                  "active_tasks": 2,
                  "agents_counts": { "working": 3 }
                },
                "headline": "Review patch in \(macFixtureRoot)/secret-repo/lib.rs",
                "activeForm": "Bearer \(bearerFixture) waiting",
                "progress": 0.6,
                "route": { "view": "needs_you", "channel": "impromptu", "thread": "post-100" }
              }
            }
            """.utf8)
        )
        let syncResp = try await coordinator.handleBridgeEnvelope(
            syncEnv,
            instanceId: validInstanceId,
            defaultWorkspaceLabel: "Homelab",
            isDemoContext: false,
            capabilityEnabled: true
        )
        XCTAssertEqual(syncResp.objectValue?["active"], JSONValue.bool(true))
        XCTAssertEqual(syncResp.objectValue?["isDemo"], JSONValue.bool(false))
        XCTAssertEqual(syncResp.objectValue?["phase"], JSONValue.string("needs_you"))
        XCTAssertEqual(syncResp.objectValue?["needsYouCount"], JSONValue.int(1))
        XCTAssertEqual(syncResp.objectValue?["runningAgents"], JSONValue.int(3))
        let lastStart = try XCTUnwrap(driver.snapshot().starts.last)
        XCTAssertFalse(lastStart.state.headline.contains(macFixtureRoot))
        XCTAssertFalse(lastStart.state.activeForm?.contains(bearerFixture) ?? false)
        XCTAssertEqual(
            lastStart.state.deepLink,
            "impromptu://open?instance=\(validInstanceId)&view=needs_you&channel=impromptu&thread=post-100"
        )

        let endIdleEnv = try BridgeEnvelope.parse(
            data: Data("""
            {
              "v": 1,
              "id": "7",
              "op": "liveActivity.sync",
              "args": {
                "runningAgents": 0,
                "needsYouCount": 0,
                "activeTasks": 0,
                "endWhenIdle": true
              }
            }
            """.utf8)
        )
        let idleResp = try await coordinator.handleBridgeEnvelope(
            endIdleEnv,
            instanceId: validInstanceId,
            defaultWorkspaceLabel: "Homelab",
            isDemoContext: false,
            capabilityEnabled: true
        )
        XCTAssertEqual(idleResp.objectValue?["active"], JSONValue.bool(false))
    }

    // MARK: - R2 regressions: stage_counts progress, repeat-after-cooldown, cross-instance isolation, reentrancy

    func testChromeSummaryReadsStageCountsDoneWithUnclampedRatioAndDeliversRepeatedPendingAfterCooldown() async throws {
        let stageCountsFrame = try JSONValue.parse(
            data: Data("""
            {
              "active_tasks": 1,
              "tasks": { "total": 4, "stage_counts": { "done": 3, "in_progress": 1 } }
            }
            """.utf8)
        )
        let snap1 = try ChromeSummarySnapshot.fromChromeSummaryJSON(stageCountsFrame)
        XCTAssertEqual(snap1.progressPermille, 750)

        // Totals above maxBadgeCount (9,999) must not saturate both numerator and denominator to 100%.
        let largeCountsFrame = try JSONValue.parse(
            data: Data("""
            {
              "active_tasks": 5,
              "tasks": { "total": 30000, "stage_counts": { "done": 15000 } }
            }
            """.utf8)
        )
        let snapLarge = try ChromeSummarySnapshot.fromChromeSummaryJSON(largeCountsFrame)
        XCTAssertEqual(snapLarge.progressPermille, 500)

        // A throttled state S2 re-sent identically after cooldown elapses must deliver without flushPending().
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )
        let s1 = ChromeSummarySnapshot(runningAgents: 1, needsYouCount: 0, activeTasks: 1, headline: "Stage 1")
        let s2 = ChromeSummarySnapshot(runningAgents: 2, needsYouCount: 0, activeTasks: 2, headline: "Stage 2")
        let started = await coordinator.sync(snapshot: s1, instanceId: validInstanceId, workspaceLabel: "Lab")
        XCTAssertTrue(started.active)

        clock.advance(1.0)
        let throttled = await coordinator.sync(snapshot: s2, instanceId: validInstanceId, workspaceLabel: "Lab")
        XCTAssertTrue(throttled.throttled)
        XCTAssertEqual(driver.snapshot().updates.count, 0)

        clock.advance(9.0)
        let delivered = await coordinator.sync(snapshot: s2, instanceId: validInstanceId, workspaceLabel: "Lab")
        XCTAssertFalse(delivered.throttled)
        XCTAssertFalse(delivered.deduplicated)
        XCTAssertEqual(driver.snapshot().updates.count, 1)
        XCTAssertEqual(driver.snapshot().updates.last?.state.headline, "Stage 2")

        // External Lock Screen dismissal (driver.update -> false) clears activeSession and allows restart.
        let firstId = try XCTUnwrap(driver.snapshot().starts.first?.activityId)
        driver.markExternallyDismissed(firstId)
        clock.advance(6.0)
        let s3 = ChromeSummarySnapshot(runningAgents: 3, needsYouCount: 0, activeTasks: 3, headline: "Stage 3")
        let afterDismiss = await coordinator.sync(snapshot: s3, instanceId: validInstanceId, workspaceLabel: "Lab")
        XCTAssertFalse(afterDismiss.active)
        let restarted = await coordinator.sync(snapshot: s3, instanceId: validInstanceId, workspaceLabel: "Lab")
        XCTAssertTrue(restarted.active)
        XCTAssertEqual(driver.snapshot().starts.count, 2)
    }

    func testCrossInstanceStatusIsolationNormalizedInstanceDisconnectAndDemoGuard() async throws {
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )
        let instanceA = "inst_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        let instanceB = "inst_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

        // Instance A starts a live activity; warm background Instance B must see active: false across
        // getStatus, non-matching end, and idle no-op sync (zero cross-instance leak).
        let syncA = try BridgeEnvelope.parse(
            data: Data(#"{"v":1,"id":"a1","op":"liveActivity.sync","args":{"runningAgents":5,"needsYouCount":2,"activeTasks":3}}"#.utf8)
        )
        let respA = try await coordinator.handleBridgeEnvelope(
            syncA,
            instanceId: instanceA,
            defaultWorkspaceLabel: "Alpha",
            isDemoContext: false,
            capabilityEnabled: true
        )
        XCTAssertEqual(respA.objectValue?["active"], JSONValue.bool(true))
        XCTAssertEqual(respA.objectValue?["runningAgents"], JSONValue.int(5))

        for rawEnv in [
            #"{"v":1,"id":"b1","op":"liveActivity.getStatus","args":{}}"#,
            #"{"v":1,"id":"b2","op":"liveActivity.end","args":{"reason":"user"}}"#,
            #"{"v":1,"id":"b3","op":"liveActivity.sync","args":{"runningAgents":0,"needsYouCount":0,"activeTasks":0}}"#,
        ] {
            let env = try BridgeEnvelope.parse(data: Data(rawEnv.utf8))
            let respB = try await coordinator.handleBridgeEnvelope(
                env,
                instanceId: instanceB,
                defaultWorkspaceLabel: "Beta",
                isDemoContext: false,
                capabilityEnabled: true
            )
            XCTAssertEqual(respB.objectValue?["active"], JSONValue.bool(false))
            XCTAssertEqual(respB.objectValue?["isDemo"], JSONValue.bool(false))
            XCTAssertEqual(respB.objectValue?["demoStep"], JSONValue.null)
            XCTAssertEqual(respB.objectValue?["phase"], JSONValue.null)
            XCTAssertEqual(respB.objectValue?["runningAgents"], JSONValue.int(0))
            XCTAssertEqual(respB.objectValue?["needsYouCount"], JSONValue.int(0))
        }
        // Instance A remains active and still sees its own counts.
        let statusA = await coordinator.status(forInstanceId: instanceA, isDemo: false)
        XCTAssertTrue(statusA.active)
        XCTAssertEqual(statusA.runningAgents, 5)

        // Auto-cycle stepDemo(onlyIfDemoActive: true) must NOT clobber Instance A into Demo Mode.
        let noClobber = await coordinator.stepDemo(defaultWorkspaceLabel: "Sudoku Demo", onlyIfDemoActive: true)
        XCTAssertTrue(noClobber.active)
        XCTAssertFalse(noClobber.isDemo)
        XCTAssertEqual(noClobber.runningAgents, 5)

        // Long valid instanceId (>= 40 chars, normalized to "workspace" on Lock Screen) must:
        // (1) fall back to instance=workspace (never instance=demo), (2) dismiss on endForDisconnect(rawId),
        // and (3) purge its cached push token so a later identical token notifies again.
        let longInstanceId = "node_" + String(repeating: "z", count: 48)
        let observedBox = ObservedTokensBox()
        await coordinator.setPushTokenObserver { inst, hex in
            observedBox.append("\(inst):\(hex)")
        }
        let longStarted = await coordinator.sync(
            snapshot: ChromeSummarySnapshot(runningAgents: 2, needsYouCount: 0, activeTasks: 1),
            instanceId: longInstanceId,
            workspaceLabel: "LongHost"
        )
        XCTAssertTrue(longStarted.active)
        let lastStart = try XCTUnwrap(driver.snapshot().starts.last)
        XCTAssertEqual(lastStart.attributes.instanceId, ImpromptuLiveActivityLimits.fallbackInstanceId)
        XCTAssertEqual(lastStart.state.deepLink, "impromptu://open?instance=workspace&view=tasks")

        await coordinator.recordPushToken(
            Data([0xAA, 0xBB]),
            forActivityId: lastStart.activityId
        )
        XCTAssertEqual(observedBox.values(), ["\(longInstanceId):aabb"])

        await coordinator.endForDisconnect(instanceId: longInstanceId)
        let afterLongDisconnect = await coordinator.status()
        XCTAssertFalse(afterLongDisconnect.active)

        // Late pushTokenUpdates arriving for a disconnected activityId are dropped cleanly.
        await coordinator.recordPushToken(
            Data([0xCC, 0xDD]),
            forActivityId: lastStart.activityId
        )
        XCTAssertEqual(observedBox.values().count, 1)

        // Re-recording the same token after disconnect fires observer again (cache was purged).
        await coordinator.recordPushToken(Data([0xAA, 0xBB]), forInstanceId: longInstanceId)
        XCTAssertEqual(observedBox.values().count, 2)
        await coordinator.endForDisconnect(instanceId: longInstanceId)
        await coordinator.recordPushToken(Data([0xAA, 0xBB]), forInstanceId: longInstanceId)
        XCTAssertEqual(observedBox.values().count, 3)

        // Reserved "demo", "..", and leading-dot non-Demo instanceIds never route to instance=demo
        // and never dismiss an active Demo Mode Live Activity.
        for trickyId in ["demo", "..", ".hidden", "imp_secretLikeId123"] {
            let attr = ImpromptuActivityAttributes(instanceId: trickyId, workspaceLabel: "Host", isDemo: false)
            XCTAssertEqual(attr.instanceId, ImpromptuLiveActivityLimits.fallbackInstanceId)
            let fb = LiveActivityDeepLink.fallback(instanceId: trickyId, isDemo: false, view: .tasks)
            XCTAssertEqual(fb.urlString, "impromptu://open?instance=workspace&view=tasks")
        }

        let demoOn = await coordinator.startDemo(workspaceLabel: "Sudoku Demo")
        XCTAssertTrue(demoOn.active && demoOn.isDemo)
        await coordinator.endForDisconnect(instanceId: "demo")
        let stillDemo1 = await coordinator.status()
        XCTAssertTrue(stillDemo1.active && stillDemo1.isDemo)
        let nonDemoEnd = try BridgeEnvelope.parse(
            data: Data(#"{"v":1,"id":"d1","op":"liveActivity.end","args":{"reason":"user"}}"#.utf8)
        )
        let nonDemoEndResp = try await coordinator.handleBridgeEnvelope(
            nonDemoEnd,
            instanceId: "demo",
            defaultWorkspaceLabel: "Host",
            isDemoContext: false,
            capabilityEnabled: true
        )
        XCTAssertEqual(nonDemoEndResp.objectValue?["active"], JSONValue.bool(false))
        let stillDemo2 = await coordinator.status()
        XCTAssertTrue(stillDemo2.active && stillDemo2.isDemo)
    }

    func testCoordinatorActorReentrancyPreventsResurrectionThrottleBypassAndOrphans() async throws {
        let driver = SuspendingLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )
        let targetId = validInstanceId
        let snap1 = ChromeSummarySnapshot(runningAgents: 1, needsYouCount: 0, activeTasks: 1, headline: "Run 1")
        let snap2 = ChromeSummarySnapshot(runningAgents: 2, needsYouCount: 0, activeTasks: 2, headline: "Run 2")
        let snap3 = ChromeSummarySnapshot(runningAgents: 3, needsYouCount: 0, activeTasks: 3, headline: "Run 3")

        // 1. Concurrent sync(snap3) while sync(snap2) is suspended in driver.update must be throttled
        //    and its pendingState must survive when sync(snap2) resumes.
        _ = await coordinator.sync(snapshot: snap1, instanceId: targetId, workspaceLabel: "Lab")
        clock.advance(6.0)
        driver.armNextUpdateGate()
        let updateTask = Task {
            await coordinator.sync(snapshot: snap2, instanceId: targetId, workspaceLabel: "Lab")
        }
        await driver.waitUntilUpdateSuspended()
        clock.advance(1.0)
        let concurrent = await coordinator.sync(snapshot: snap3, instanceId: targetId, workspaceLabel: "Lab")
        XCTAssertTrue(concurrent.throttled, "Concurrent sync inside cooldown must not bypass throttle")
        driver.releaseNextUpdate()
        let resumed = await updateTask.value
        XCTAssertTrue(resumed.active)
        XCTAssertTrue(resumed.throttled, "Pending snap3 must remain queued after snap2 finishes updating")
        let pendingDelay = await coordinator.pendingFlushDelaySeconds()
        XCTAssertNotNil(pendingDelay)

        // 2. Disconnect while sync() is suspended in driver.update must NOT resurrect the ended session,
        //    and a subsequent sync() must cleanly start a fresh activity.
        clock.advance(6.0)
        driver.armNextUpdateGate()
        let updateBeforeDisconnect = Task {
            await coordinator.sync(snapshot: snap3, instanceId: targetId, workspaceLabel: "Lab")
        }
        await driver.waitUntilUpdateSuspended()
        await coordinator.endForDisconnect(instanceId: targetId)
        driver.releaseNextUpdate()
        let afterDisconnectResume = await updateBeforeDisconnect.value
        XCTAssertFalse(afterDisconnectResume.active)
        let postStatus = await coordinator.status()
        XCTAssertFalse(postStatus.active)
        let freshAfterDisconnect = await coordinator.sync(
            snapshot: snap1,
            instanceId: targetId,
            workspaceLabel: "Lab"
        )
        XCTAssertTrue(freshAfterDisconnect.active)
        await coordinator.endForDisconnect(instanceId: targetId)

        // 3. stopDemo() while stepDemo() is suspended in driver.update must NOT resurrect Demo Mode.
        _ = await coordinator.startDemo(workspaceLabel: "Sudoku Demo")
        driver.armNextUpdateGate()
        let stepTask = Task {
            await coordinator.stepDemo(defaultWorkspaceLabel: "Sudoku Demo")
        }
        await driver.waitUntilUpdateSuspended()
        _ = await coordinator.stopDemo()
        driver.releaseNextUpdate()
        let stepAfterStop = await stepTask.value
        XCTAssertFalse(stepAfterStop.active)
        let postDemoStop = await coordinator.status()
        XCTAssertFalse(postDemoStop.active)

        // 4. Two concurrent starts: superseded first start immediately ends its orphaned activityId,
        //    leaving exactly the second activity live.
        driver.armNextStartGate()
        let firstStart = Task {
            await coordinator.sync(snapshot: snap1, instanceId: "inst_11111111111111111111111111111111", workspaceLabel: "One")
        }
        await driver.waitUntilStartSuspended()
        let secondStart = await coordinator.sync(
            snapshot: snap2,
            instanceId: "inst_22222222222222222222222222222222",
            workspaceLabel: "Two"
        )
        XCTAssertTrue(secondStart.active)
        XCTAssertEqual(secondStart.runningAgents, 2)
        let orphanId = driver.releaseNextStart()
        _ = await firstStart.value
        let liveIds = driver.liveActivityIds()
        XCTAssertEqual(liveIds.count, 1, "Superseded concurrent start must not leave an orphaned activity")
        XCTAssertFalse(liveIds.contains(orphanId))
        let postRace = await coordinator.status()
        XCTAssertTrue(postRace.active)
        XCTAssertEqual(postRace.runningAgents, 2)

        // 5. Disconnect during suspended driver.start immediately ends the started activity.
        await coordinator.endForDisconnect(instanceId: nil)
        driver.armNextStartGate()
        let disconnectedStart = Task {
            await coordinator.sync(snapshot: snap1, instanceId: targetId, workspaceLabel: "Lab")
        }
        await driver.waitUntilStartSuspended()
        await coordinator.endForDisconnect(instanceId: targetId)
        let disconnectedId = driver.releaseNextStart()
        let disconnectedResult = await disconnectedStart.value
        XCTAssertFalse(disconnectedResult.active)
        XCTAssertTrue(driver.endedActivityIds().contains(disconnectedId))
        XCTAssertTrue(driver.liveActivityIds().isEmpty)

        // 6. Authorization revocation during suspended driver.start immediately ends the started activity.
        driver.armNextStartGate()
        let revokedStart = Task {
            await coordinator.sync(snapshot: snap1, instanceId: targetId, workspaceLabel: "Lab")
        }
        await driver.waitUntilStartSuspended()
        driver.setEnabled(false)
        _ = await coordinator.handleAuthorizationChanged(enabled: false)
        let revokedId = driver.releaseNextStart()
        let revokedResult = await revokedStart.value
        XCTAssertFalse(revokedResult.active)
        XCTAssertTrue(driver.endedActivityIds().contains(revokedId))
        XCTAssertTrue(driver.liveActivityIds().isEmpty)
    }

    // MARK: - End-to-end ImpHostGate, passive chrome_summary, and deep-link router wiring

    func testImpHostGateAuthorizesAndDispatchesLiveActivityV1EndToEnd() async throws {
        let server = try NormalizedServerURL.parse("https://box.example.ts.net/imp")
        let mainFrame = FrameContext(
            isMainFrame: true,
            securityOrigin: server.origin,
            frameURL: URL(string: "https://box.example.ts.net/imp/?view=tasks"),
            webViewURL: URL(string: "https://box.example.ts.net/imp/?view=tasks")
        )
        let subframe = FrameContext(
            isMainFrame: false,
            securityOrigin: server.origin,
            frameURL: URL(string: "https://box.example.ts.net/imp/widget_frame"),
            webViewURL: URL(string: "https://box.example.ts.net/imp/?view=tasks")
        )

        var liveGate = ImpHostGate(
            pairedServer: server,
            capabilities: ImpromptuConstants.impHostCapabilities,
            isDemoContext: false
        )
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )

        // Subframe is rejected before reaching liveActivity decoding.
        XCTAssertThrowsError(
            try liveGate.authorize(
                frame: subframe,
                body: ["v": 1, "id": "0", "op": "liveActivity.getStatus", "args": [:]],
                now: 1.0,
                isOnline: true
            )
        )

        // Paired Zone B round-trips getStatus -> sync(chromeSummary) -> end (even while offline).
        let getReq = try liveGate.authorize(
            frame: mainFrame,
            body: ["v": 1, "id": "1", "op": "liveActivity.getStatus", "args": [:]],
            now: 1.0,
            isOnline: false
        )
        XCTAssertEqual(getReq, .liveActivity(.getStatus))

        let syncBody: [String: Any] = [
            "v": 1,
            "id": "2",
            "op": "liveActivity.sync",
            "args": [
                "chromeSummary": [
                    "store_id": "main",
                    "waiting_for_me_count": 1,
                    "open_approvals": 1,
                    "active_tasks": 3,
                    "agents_counts": ["working": 2],
                    "tasks": ["total": 5, "stage_counts": ["done": 2]],
                ],
                "endWhenIdle": true,
            ],
        ]
        let syncReq = try liveGate.authorize(frame: mainFrame, body: syncBody, now: 2.0, isOnline: true)
        guard case let .liveActivity(decodedSync) = syncReq else {
            return XCTFail("Expected .liveActivity, got \(syncReq)")
        }
        XCTAssertEqual(decodedSync.op, .sync)
        let synced = await coordinator.dispatch(
            decodedSync,
            instanceId: validInstanceId,
            defaultWorkspaceLabel: "Workstation",
            isDemoContext: false
        )
        XCTAssertTrue(synced.active)
        XCTAssertFalse(synced.isDemo)
        XCTAssertEqual(synced.phase, .needsYou)
        XCTAssertEqual(synced.needsYouCount, 2)
        XCTAssertEqual(synced.runningAgents, 2)
        XCTAssertEqual(synced.activeTasks, 3)
        let lastState = try XCTUnwrap(driver.lastDeliveredState())
        XCTAssertEqual(lastState.progressPermille, 400)
        XCTAssertEqual(
            lastState.deepLink,
            "impromptu://open?instance=\(validInstanceId)&view=needs_you"
        )

        // Paired Zone B rejects Demo-only ops and cross-instance keys.
        for demoOp in ["liveActivity.startDemo", "liveActivity.stepDemo", "liveActivity.stopDemo"] {
            XCTAssertThrowsError(
                try liveGate.authorize(
                    frame: mainFrame,
                    body: ["v": 1, "id": "demo", "op": demoOp, "args": [:]],
                    now: 3.0,
                    isOnline: true
                )
            ) { err in
                XCTAssertEqual(err as? BridgeError, .unknownOp(demoOp))
            }
        }
        XCTAssertThrowsError(
            try liveGate.authorize(
                frame: mainFrame,
                body: [
                    "v": 1,
                    "id": "xinst",
                    "op": "liveActivity.end",
                    "args": ["pairing_id": "other", "reason": "disconnect"],
                ],
                now: 3.1,
                isOnline: true
            )
        ) { err in
            XCTAssertEqual(err as? BridgeError, .crossInstanceHandleForbidden("pairing_id"))
        }

        // Offline teardown still succeeds cleanly.
        let endReq = try liveGate.authorize(
            frame: mainFrame,
            body: [
                "v": 1,
                "id": "4",
                "op": "liveActivity.end",
                "args": ["reason": "disconnect", "immediate": true],
            ],
            now: 4.0,
            isOnline: false
        )
        guard case let .liveActivity(decodedEnd) = endReq else {
            return XCTFail("Expected .liveActivity end")
        }
        let ended = await coordinator.dispatch(
            decodedEnd,
            instanceId: validInstanceId,
            defaultWorkspaceLabel: "Workstation",
            isDemoContext: false
        )
        XCTAssertFalse(ended.active)

        // Capability-disabled gate fails closed even on getStatus.
        let unsupportedCaps = LiveActivityBridgeContract.capabilities(
            base: ImpromptuConstants.impHostCapabilities,
            isSupported: false
        )
        var disabledGate = ImpHostGate(
            pairedServer: server,
            capabilities: unsupportedCaps,
            isDemoContext: false
        )
        XCTAssertThrowsError(
            try disabledGate.authorize(
                frame: mainFrame,
                body: ["v": 1, "id": "5", "op": "liveActivity.getStatus", "args": [:]],
                now: 5.0,
                isOnline: true
            )
        ) { err in
            XCTAssertEqual(err as? BridgeError, .unknownOp("liveActivity.getStatus"))
        }

        // Embedded Demo Mode gate accepts all 4 Demo stages while offline (isOnline: false).
        let demoURL = try NormalizedServerURL.parse("http://127.0.0.1:51234", requireExplicitScheme: true)
        let demoFrame = FrameContext(
            isMainFrame: true,
            securityOrigin: demoURL.origin,
            frameURL: URL(string: "http://127.0.0.1:51234/?channel=sudoku"),
            webViewURL: URL(string: "http://127.0.0.1:51234/?channel=sudoku")
        )
        var demoGate = ImpHostGate(
            pairedServer: demoURL,
            capabilities: ImpromptuConstants.impHostDemoCapabilities,
            isDemoContext: true
        )
        let demoStart = try demoGate.authorize(
            frame: demoFrame,
            body: ["v": 1, "id": "d1", "op": "liveActivity.startDemo", "args": [:]],
            now: 6.0,
            isOnline: false
        )
        guard case let .liveActivity(demoStartReq) = demoStart else {
            return XCTFail("Expected demo start")
        }
        let s0 = await coordinator.dispatch(
            demoStartReq,
            instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
            defaultWorkspaceLabel: ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
            isDemoContext: true
        )
        XCTAssertTrue(s0.active)
        XCTAssertTrue(s0.isDemo)
        XCTAssertEqual(s0.demoStepIndex, 0)

        let demoStep = try demoGate.authorize(
            frame: demoFrame,
            body: ["v": 1, "id": "d2", "op": "liveActivity.stepDemo", "args": [:]],
            now: 7.0,
            isOnline: false
        )
        guard case let .liveActivity(demoStepReq) = demoStep else {
            return XCTFail("Expected demo step")
        }
        let s1 = await coordinator.dispatch(
            demoStepReq,
            instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
            defaultWorkspaceLabel: ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
            isDemoContext: true
        )
        XCTAssertEqual(s1.demoStepIndex, 1)
        XCTAssertEqual(s1.phase, .needsYou)

        let demoStop = try demoGate.authorize(
            frame: demoFrame,
            body: ["v": 1, "id": "d3", "op": "liveActivity.stopDemo", "args": [:]],
            now: 8.0,
            isOnline: false
        )
        guard case let .liveActivity(demoStopReq) = demoStop else {
            return XCTFail("Expected demo stop")
        }
        let stopped = await coordinator.dispatch(
            demoStopReq,
            instanceId: ImpromptuLiveActivityLimits.demoInstanceId,
            defaultWorkspaceLabel: ImpromptuLiveActivityLimits.defaultDemoWorkspaceLabel,
            isDemoContext: true
        )
        XCTAssertFalse(stopped.active)
    }

    #if canImport(JavaScriptCore)
    func testBootstrapScriptForwardsChromeSummaryAndNavigatesNeedsYouDeepLinks() async throws {
        let server = try NormalizedServerURL.parse("https://box.example.ts.net/imp")
        let channel = "__imp_host_ev_test"
        let token = "tok_fixture_alpha"
        let script = ImpHostScripts.makeBootstrapScript(
            pairedServer: server,
            eventChannel: channel,
            eventToken: token,
            initialInsets: SafeInsets(top: 59, right: 0, bottom: 34, left: 0, keyboard: 0),
            enableOfflineBootGuard: false,
            capabilities: ImpromptuConstants.impHostCapabilities,
            isDemoContext: false
        )

        let ctx = try XCTUnwrap(JSContext())
        _ = ctx.evaluateScript("""
        var __posted = [];
        var __popCount = 0;
        var __deepLinks = [];
        var __activeReply = true;
        var __winListeners = {};
        function EventTarget() {}
        EventTarget.prototype.addEventListener = function(type, fn) {
          if (!this.__l) this.__l = {};
          if (!this.__l[type]) this.__l[type] = [];
          this.__l[type].push(fn);
        };
        EventTarget.prototype.removeEventListener = function(type, fn) {
          if (!this.__l || !this.__l[type]) return;
          this.__l[type] = this.__l[type].filter(function(f) { return f !== fn; });
        };
        EventTarget.prototype.dispatchEvent = function(ev) {
          var list = (this.__l && this.__l[ev.type]) ? this.__l[ev.type].slice() : [];
          for (var i = 0; i < list.length; i += 1) list[i](ev);
          return true;
        };
        function Event(type) { this.type = type; }
        function PopStateEvent(type) { this.type = type; }
        function CustomEvent(type, init) { this.type = type; this.detail = init && init.detail; }
        function URLSearchParams(raw) {
          this.__entries = [];
          var s = typeof raw === 'string' ? raw.replace(/^\\?/, '') : '';
          if (s.length > 0) {
            var parts = s.split('&');
            for (var i = 0; i < parts.length; i += 1) {
              var eq = parts[i].indexOf('=');
              var k = eq >= 0 ? decodeURIComponent(parts[i].slice(0, eq)) : decodeURIComponent(parts[i]);
              var v = eq >= 0 ? decodeURIComponent(parts[i].slice(eq + 1)) : '';
              this.__entries.push([k, v]);
            }
          }
        }
        URLSearchParams.prototype.get = function(k) {
          for (var i = 0; i < this.__entries.length; i += 1) {
            if (this.__entries[i][0] === k) return this.__entries[i][1];
          }
          return null;
        };
        URLSearchParams.prototype.set = function(k, v) {
          for (var i = 0; i < this.__entries.length; i += 1) {
            if (this.__entries[i][0] === k) { this.__entries[i][1] = String(v); return; }
          }
          this.__entries.push([k, String(v)]);
        };
        URLSearchParams.prototype.toString = function() {
          return this.__entries.map(function(e) {
            return encodeURIComponent(e[0]) + '=' + encodeURIComponent(e[1]);
          }).join('&');
        };
        function URL(input, base) {
          var str = String(input);
          if (/^https?:\\/\\//i.test(str)) {
            var m = str.match(/^(https?:\\/\\/[^/?#]+)([^?#]*)/i);
            this.origin = m[1];
            this.pathname = m[2] || '/';
          } else {
            var bm = String(base).match(/^(https?:\\/\\/[^/?#]+)([^?#]*)/i);
            this.origin = bm[1];
            if (str.charAt(0) === '/') {
              this.pathname = str.split(/[?#]/)[0];
            } else {
              var dir = (bm[2] || '/').replace(/[^/]*$/, '');
              this.pathname = (dir + str).split(/[?#]/)[0];
            }
          }
        }
        function SharedWorker(url) {
          this.url = url;
          this.port = new EventTarget();
          this.port.start = function() {};
        }
        function EventSource(url) {
          this.url = url;
        }
        EventSource.prototype = Object.create(EventTarget.prototype);
        EventSource.prototype.constructor = EventSource;

        var document = { documentElement: { style: { setProperty: function() {} } }, addEventListener: function() {} };
        var window = new EventTarget();
        window.location = {
          origin: 'https://box.example.ts.net',
          pathname: '/imp/',
          search: '',
          hash: '',
          href: 'https://box.example.ts.net/imp/'
        };
        function __applyHistoryUrl(target) {
          var q = String(target).indexOf('?');
          window.location.pathname = q >= 0 ? String(target).slice(0, q) : String(target);
          window.location.search = q >= 0 ? String(target).slice(q) : '';
          window.location.href = window.location.origin + window.location.pathname + window.location.search;
        }
        window.history = {
          pushState: function(_state, _title, target) { __applyHistoryUrl(target); },
          replaceState: function(_state, _title, target) { __applyHistoryUrl(target); }
        };
        window.addEventListener('popstate', function() { __popCount += 1; });
        window.SharedWorker = SharedWorker;
        window.EventSource = EventSource;
        window.webkit = {
          messageHandlers: {
            impHost: {
              postMessage: function(msg) {
                __posted.push(msg);
                return Promise.resolve({ supported: true, enabled: true, active: __activeReply });
              }
            }
          }
        };
        window.top = window;
        window.self = window;
        """)
        _ = ctx.evaluateScript(script)
        XCTAssertNil(ctx.exception, "Bootstrap threw: \(String(describing: ctx.exception))")

        // 1. SharedWorker chrome_summary auto-forwards, deduplicates identical counts, ignores secondary stores,
        //    and tears down on auth_required.
        _ = ctx.evaluateScript("""
        var sw = new window.SharedWorker('/imp/dist/sse_worker.abc123.js');
        sw.port.dispatchEvent({ type: 'message', data: {
          type: 'chrome_summary',
          summary: {
            store_id: 'default',
            rev: 10,
            waiting_for_me_count: 0,
            waiting_count: 0,
            open_approvals: 0,
            active_tasks: 2,
            tasks: { total: 4, stage_counts: { done: 1, in_progress: 2 } },
            extras: {}
          }
        } });
        // Identical counts with higher rev must deduplicate.
        sw.port.dispatchEvent({ type: 'message', data: {
          type: 'chrome_summary',
          summary: {
            store_id: 'default',
            rev: 11,
            waiting_for_me_count: 0,
            waiting_count: 0,
            open_approvals: 0,
            active_tasks: 2,
            tasks: { total: 4, stage_counts: { done: 1, in_progress: 2 } },
            extras: {}
          }
        } });
        // Non-default secondary store (`DEFAULT_STORE_ID = "default"`) must not clobber default's Live Activity.
        sw.port.dispatchEvent({ type: 'message', data: {
          type: 'chrome_summary',
          summary: { store_id: 'aux', rev: 1, waiting_for_me_count: 0, active_tasks: 0 }
        } });
        // Needs-you bump forwards immediately.
        sw.port.dispatchEvent({ type: 'message', data: {
          type: 'chrome_summary',
          summary: {
            store_id: 'default',
            rev: 12,
            waiting_for_me_count: 1,
            open_approvals: 0,
            active_tasks: 2,
            tasks: { total: 4, stage_counts: { done: 2 } }
          }
        } });
        """)
        XCTAssertNil(ctx.exception)
        XCTAssertEqual(ctx.evaluateScript("__posted.length")?.toInt32(), 2)

        // Feed the actual JS-produced envelope directly into ImpHostGate + LiveActivityCoordinator.
        let mainFrame = FrameContext(
            isMainFrame: true,
            securityOrigin: server.origin,
            frameURL: URL(string: "https://box.example.ts.net/imp/"),
            webViewURL: URL(string: "https://box.example.ts.net/imp/")
        )
        var gate = ImpHostGate(pairedServer: server)
        let driver = MockLiveActivityDriver()
        let clock = TestClock()
        let coordinator = LiveActivityCoordinator(
            driver: driver,
            nowDate: { clock.nowDate() },
            nowMonotonic: { clock.nowMono() }
        )
        let rawFirst = try XCTUnwrap(ctx.evaluateScript("__posted[0]")?.toDictionary())
        let req0 = try gate.authorize(frame: mainFrame, body: rawFirst, now: 1.0, isOnline: true)
        guard case let .liveActivity(liveReq0) = req0 else {
            return XCTFail("Expected liveActivity.sync")
        }
        let st0 = await coordinator.dispatch(
            liveReq0,
            instanceId: validInstanceId,
            defaultWorkspaceLabel: "Workstation",
            isDemoContext: false
        )
        XCTAssertTrue(st0.active)
        XCTAssertEqual(st0.phase, .running)
        XCTAssertEqual(st0.activeTasks, 2)
        XCTAssertEqual(driver.lastDeliveredState()?.progressPermille, 250)

        clock.advance(3.0)
        let rawSecond = try XCTUnwrap(ctx.evaluateScript("__posted[1]")?.toDictionary())
        let req1 = try gate.authorize(frame: mainFrame, body: rawSecond, now: 4.0, isOnline: true)
        guard case let .liveActivity(liveReq1) = req1 else {
            return XCTFail("Expected liveActivity.sync")
        }
        let st1 = await coordinator.dispatch(
            liveReq1,
            instanceId: validInstanceId,
            defaultWorkspaceLabel: "Workstation",
            isDemoContext: false
        )
        XCTAssertEqual(st1.phase, .needsYou)
        XCTAssertEqual(st1.needsYouCount, 1)
        XCTAssertEqual(driver.lastDeliveredState()?.progressPermille, 500)

        // auth_required ends the active Live Activity immediately with reason=disconnect.
        _ = ctx.evaluateScript("sw.port.dispatchEvent({ type: 'message', data: { type: 'status', state: 'auth_required' } });")
        XCTAssertEqual(ctx.evaluateScript("__posted.length")?.toInt32(), 3)
        XCTAssertEqual(ctx.evaluateScript("__posted[2].op")?.toString(), "liveActivity.end")
        XCTAssertEqual(ctx.evaluateScript("__posted[2].args.reason")?.toString(), "disconnect")
        XCTAssertEqual(ctx.evaluateScript("__posted[2].args.immediate")?.toBool(), true)

        // 2. EventSource fallback (/imp/api/events) forwards; off-origin & outside-basePath are ignored.
        _ = ctx.evaluateScript("""
        var es = new window.EventSource('/imp/api/events?since=0');
        es.dispatchEvent({ type: 'chrome_summary', data: JSON.stringify({ store_id: 'default', active_tasks: 1, waiting_for_me_count: 0 }) });
        var esOffOrigin = new window.EventSource('https://evil.example/imp/api/events');
        esOffOrigin.dispatchEvent({ type: 'chrome_summary', data: JSON.stringify({ store_id: 'default', active_tasks: 9 }) });
        var esOutsideBase = new window.EventSource('/api/events');
        esOutsideBase.dispatchEvent({ type: 'chrome_summary', data: JSON.stringify({ store_id: 'default', active_tasks: 8 }) });
        """)
        XCTAssertNil(ctx.exception)
        XCTAssertEqual(ctx.evaluateScript("__posted.length")?.toInt32(), 4)
        XCTAssertEqual(ctx.evaluateScript("__posted[3].args.chromeSummary.active_tasks")?.toInt32(), 1)

        // Native resume resets dedupe so returning to a warm slot immediately re-syncs.
        _ = ctx.evaluateScript("""
        window.dispatchEvent(new CustomEvent('\(channel)', { detail: { token: '\(token)', kind: 'resume', payload: { hiddenMs: 500 } } }));
        es.dispatchEvent({ type: 'chrome_summary', data: JSON.stringify({ store_id: 'default', active_tasks: 1, waiting_for_me_count: 0 }) });
        """)
        XCTAssertEqual(ctx.evaluateScript("__posted.length")?.toInt32(), 5)

        // Idle chrome_summary ends the active Live Activity via endWhenIdle=true.
        _ = ctx.evaluateScript("""
        es.dispatchEvent({ type: 'chrome_summary', data: JSON.stringify({ store_id: 'default', active_tasks: 0, waiting_for_me_count: 0, open_approvals: 0 }) });
        """)
        XCTAssertEqual(ctx.evaluateScript("__posted.length")?.toInt32(), 6)
        clock.advance(3.0)
        let rawIdle = try XCTUnwrap(ctx.evaluateScript("__posted[5]")?.toDictionary())
        let idleReq = try gate.authorize(frame: mainFrame, body: rawIdle, now: 7.0, isOnline: true)
        guard case let .liveActivity(liveIdleReq) = idleReq else {
            return XCTFail("Expected liveActivity.sync idle teardown")
        }
        let idleStatus = await coordinator.dispatch(
            liveIdleReq,
            instanceId: validInstanceId,
            defaultWorkspaceLabel: "Workstation",
            isDemoContext: false
        )
        XCTAssertFalse(idleStatus.active)

        // 3. Deep-link delivery:
        //    (a) Pre-ready `needs_you` (no thread) never leaks unowned `view: 'needs_you'` into
        //        `onDeepLink` (where Workbench's pre-`markReady()` buffer would fall back to `chat`);
        //        instead it arms `pendingNeedsYou` and flushes to Tasks Global `filter=needs_you`
        //        strictly after `offline.reportShellState({ status: 'ready' })` resolves.
        //    (b) Post-ready `needs_you` (no thread) pushes `/?view=tasks&tab=global&filter=needs_you`
        //        and dispatches `popstate` directly (no duplicate history entry).
        //    (c) `needs_you` WITH `thread` dispatches normalized `{ view: 'chat', channel, thread }`
        //        (omitting `channel: 'main'`) straight through `onDeepLink` without extra history churn.
        _ = ctx.evaluateScript("""
        window.ImpHost.lifecycle.onDeepLink(function(route) {
          __deepLinks.push(route);
        });
        window.dispatchEvent(new CustomEvent('\(channel)', {
          detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'needs_you', channel: 'sudoku' } }
        }));
        """)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks.length")?.toInt32(), 0)
        XCTAssertEqual(ctx.evaluateScript("__popCount")?.toInt32(), 0)
        XCTAssertEqual(
            ctx.evaluateScript("window.location.pathname + window.location.search")?.toString(),
            "/imp/"
        )

        // Superseding pre-ready `needs_you` with `diff` cancels the deferred `needs_you` route;
        // re-dispatching pre-ready `needs_you` before `reportShellState('ready')` then flushes cleanly.
        _ = ctx.evaluateScript("""
        window.dispatchEvent(new CustomEvent('\(channel)', {
          detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'diff' } }
        }));
        window.dispatchEvent(new CustomEvent('\(channel)', {
          detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'needs_you', channel: 'sudoku' } }
        }));
        var __timers = [];
        function setTimeout(fn) { __timers.push(fn); return __timers.length; }
        var __readyOrder = [];
        window.addEventListener('popstate', function() { __readyOrder.push('popstate'); });
        window.ImpHost.offline.reportShellState({ status: 'ready', uiVersion: '0.0.1640' })
          .then(function() { return Promise.resolve(); })
          .then(function() { __readyOrder.push('markReady'); });
        """)
        XCTAssertNil(ctx.exception)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks.length")?.toInt32(), 1)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[0].view")?.toString(), "diff")
        XCTAssertEqual(ctx.evaluateScript("__timers.length")?.toInt32(), 1)
        XCTAssertEqual(ctx.evaluateScript("__readyOrder.join(',')")?.toString(), "markReady")
        _ = ctx.evaluateScript("while (__timers.length > 0) { (__timers.shift())(); }")
        XCTAssertEqual(
            ctx.evaluateScript("__readyOrder.join(',')")?.toString(),
            "markReady,popstate"
        )
        XCTAssertEqual(
            ctx.evaluateScript("window.location.pathname + window.location.search")?.toString(),
            "/imp/?view=tasks&tab=global&filter=needs_you"
        )
        XCTAssertEqual(ctx.evaluateScript("__popCount")?.toInt32(), 1)

        // Post-ready in-place `needs_you` navigates immediately without invoking `onDeepLink`.
        _ = ctx.evaluateScript("""
        window.history.pushState(null, '', '/imp/?view=chat');
        window.dispatchEvent(new CustomEvent('\(channel)', {
          detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'needs_you' } }
        }));
        """)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks.length")?.toInt32(), 1)
        XCTAssertEqual(
            ctx.evaluateScript("window.location.pathname + window.location.search")?.toString(),
            "/imp/?view=tasks&tab=global&filter=needs_you"
        )
        XCTAssertEqual(ctx.evaluateScript("__popCount")?.toInt32(), 2)

        // `needs_you` with `thread` forwards normalized `{ view: 'chat', channel, thread }`;
        // `channel: 'main'` is omitted so Workbench opens the default channel's thread cleanly.
        _ = ctx.evaluateScript("""
        window.dispatchEvent(new CustomEvent('\(channel)', {
          detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'needs_you', channel: 'sudoku', thread: 'post-42' } }
        }));
        window.dispatchEvent(new CustomEvent('\(channel)', {
          detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'needs_you', channel: 'main', thread: 'post-99' } }
        }));
        """)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks.length")?.toInt32(), 3)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[1].view")?.toString(), "chat")
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[1].channel")?.toString(), "sudoku")
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[1].thread")?.toString(), "post-42")
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[2].view")?.toString(), "chat")
        XCTAssertTrue(ctx.evaluateScript("__deepLinks[2].channel === undefined")?.toBool() == true)
        XCTAssertEqual(ctx.evaluateScript("__deepLinks[2].thread")?.toString(), "post-99")
        XCTAssertEqual(ctx.evaluateScript("__popCount")?.toInt32(), 2)

        // 4. Secondary store -> canonical `default` store promotion, explicit `liveActivity.sync`
        //    override, and in-flight `sync` + immediate `auth_required` race hardening.
        let raceCtx = try XCTUnwrap(JSContext())
        _ = raceCtx.evaluateScript("""
        var __racePosts = [];
        var __pendingResolvers = [];
        function EventTarget() {}
        EventTarget.prototype.addEventListener = function(type, fn) {
          this.__l = this.__l || {}; (this.__l[type] = this.__l[type] || []).push(fn);
        };
        EventTarget.prototype.removeEventListener = function() {};
        EventTarget.prototype.dispatchEvent = function(ev) {
          var list = (this.__l && this.__l[ev.type]) || [];
          for (var i = 0; i < list.length; i += 1) list[i](ev);
        };
        function URL(raw, base) {
          var str = String(raw);
          var bm = String(base || 'https://box.example.ts.net/imp/').match(/^(https?:\\/\\/[^/?#]+)([^?#]*)/i);
          this.origin = bm[1];
          this.pathname = str.charAt(0) === '/' ? str.split(/[?#]/)[0] : ((bm[2] || '/').replace(/[^/]*$/, '') + str).split(/[?#]/)[0];
        }
        function SharedWorker() { this.port = new EventTarget(); }
        var document = { addEventListener: function() {} };
        var window = new EventTarget();
        window.location = { origin: 'https://box.example.ts.net', pathname: '/imp/', href: 'https://box.example.ts.net/imp/' };
        window.SharedWorker = SharedWorker;
        window.webkit = {
          messageHandlers: {
            impHost: {
              postMessage: function(msg) {
                __racePosts.push(msg);
                return new Promise(function(resolve) {
                  __pendingResolvers.push({ op: msg.op, resolve: resolve });
                });
              }
            }
          }
        };
        window.top = window;
        window.self = window;
        """)
        _ = raceCtx.evaluateScript(script)
        _ = raceCtx.evaluateScript("""
        var rsw = new window.SharedWorker('/imp/dist/sse_worker.js');
        // Auxiliary store arrives first, then canonical `default` arrives with identical counts
        // and promotes primaryStoreId to `default`; subsequent `aux` frames are ignored.
        rsw.port.dispatchEvent({ type: 'message', data: { type: 'chrome_summary', summary: { store_id: 'aux', active_tasks: 2 } } });
        rsw.port.dispatchEvent({ type: 'message', data: { type: 'chrome_summary', summary: { store_id: 'default', active_tasks: 2 } } });
        rsw.port.dispatchEvent({ type: 'message', data: { type: 'chrome_summary', summary: { store_id: 'aux', active_tasks: 9 } } });
        // auth_required arrives BEFORE either liveActivity.sync reply resolves -> must still end immediately.
        rsw.port.dispatchEvent({ type: 'message', data: { type: 'status', state: 'auth_required' } });
        """)
        // All 3 envelopes are now in-flight in `__pendingResolvers`; resolve late `sync` replies `{ active: true }`.
        _ = raceCtx.evaluateScript("""
        while (__pendingResolvers.length > 0) {
          var item = __pendingResolvers.shift();
          item.resolve(item.op === 'liveActivity.sync' ? { active: true } : { active: false });
        }
        """)
        // Microtasks from the late `sync` replies have now drained; a second `auth_required` must NOT
        // emit a spurious duplicate `liveActivity.end` because `liveSyncGen` invalidated them.
        _ = raceCtx.evaluateScript("""
        rsw.port.dispatchEvent({ type: 'message', data: { type: 'status', state: 'auth_required' } });
        // Explicit caller sync pauses passive SSE overrides until explicit end; camelCase
        // WireChromeSummary keys also map cleanly once passive auto-sync resumes.
        window.ImpHost.liveActivity.sync({ chromeSummary: { runningAgents: 4, activeTasks: 4, headline: 'Pinned run' } });
        rsw.port.dispatchEvent({ type: 'message', data: { type: 'chrome_summary', summary: { storeId: 'default', activeTasks: 0 } } });
        window.ImpHost.liveActivity.end({ reason: 'completed' });
        rsw.port.dispatchEvent({ type: 'message', data: {
          type: 'chrome_summary',
          summary: {
            storeId: 'default',
            waitingForMeCount: 1,
            openApprovals: 2,
            activeTasks: 3,
            flywheelNeedsYou: 1,
            diffAttention: 2,
            agentsCounts: { working: 2 },
            tasks: { total: 5, stageCounts: { done: 2 } },
            activeForm: 'Verifying host wiring'
          }
        } });
        // Pre-ready `needs_you` followed solely by `diff` before `reportShellState('ready')` must NOT
        // trigger a delayed `needs_you` navigation after `ready` settles.
        function CustomEvent(type, init) { this.type = type; this.detail = init && init.detail; }
        var __raceTimers = [];
        function setTimeout(fn) { __raceTimers.push(fn); return __raceTimers.length; }
        var __racePops = 0;
        window.history = { pushState: function() { __racePops += 100; } };
        window.addEventListener('popstate', function() { __racePops += 1; });
        window.dispatchEvent(new CustomEvent('\(channel)', { detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'needs_you' } } }));
        window.dispatchEvent(new CustomEvent('\(channel)', { detail: { token: '\(token)', kind: 'deepLink', payload: { view: 'diff' } } }));
        window.ImpHost.offline.reportShellState({ status: 'ready', uiVersion: '0.0.1640' });
        """)
        _ = raceCtx.evaluateScript("""
        while (__pendingResolvers.length > 0) { (__pendingResolvers.shift()).resolve({ ok: true }); }
        """)
        _ = raceCtx.evaluateScript("""
        while (__raceTimers.length > 0) { (__raceTimers.shift())(); }
        """)
        XCTAssertNil(raceCtx.exception)
        XCTAssertEqual(
            raceCtx.evaluateScript("__racePosts.map(function(m) { return m.op; }).join(',')")?.toString(),
            "liveActivity.sync,liveActivity.sync,liveActivity.end,liveActivity.sync,liveActivity.end,liveActivity.sync,offline.reportShellState"
        )
        XCTAssertEqual(
            raceCtx.evaluateScript("__racePosts[5].args.chromeSummary.active_tasks")?.toInt32(),
            3
        )
        XCTAssertEqual(
            raceCtx.evaluateScript("__racePosts[5].args.chromeSummary.waiting_for_me_count")?.toInt32(),
            1
        )
        XCTAssertEqual(
            raceCtx.evaluateScript("__racePosts[5].args.chromeSummary.open_approvals")?.toInt32(),
            2
        )
        XCTAssertEqual(
            raceCtx.evaluateScript("__racePosts[5].args.chromeSummary.agents_counts.working")?.toInt32(),
            2
        )
        XCTAssertEqual(
            raceCtx.evaluateScript("__racePosts[5].args.chromeSummary.tasks.stage_counts.done")?.toInt32(),
            2
        )
        XCTAssertEqual(
            raceCtx.evaluateScript("__racePosts[5].args.chromeSummary.active_form")?.toString(),
            "Verifying host wiring"
        )
        XCTAssertEqual(raceCtx.evaluateScript("__racePops")?.toInt32(), 0)

        // 5. Demo Mode (`isDemoContext: true`) never wraps SharedWorker/EventSource even if capabilities overlap.
        let demoScript = ImpHostScripts.makeBootstrapScript(
            pairedServer: server,
            eventChannel: channel,
            eventToken: token,
            initialInsets: .zero,
            enableOfflineBootGuard: false,
            capabilities: ImpromptuConstants.impHostCapabilities,
            isDemoContext: true
        )
        let demoCtx = try XCTUnwrap(JSContext())
        _ = demoCtx.evaluateScript("""
        var __demoPosts = [];
        function EventTarget() {}
        EventTarget.prototype.addEventListener = function(type, fn) {
          this.__l = this.__l || {}; (this.__l[type] = this.__l[type] || []).push(fn);
        };
        EventTarget.prototype.removeEventListener = function() {};
        EventTarget.prototype.dispatchEvent = function(ev) {
          var list = (this.__l && this.__l[ev.type]) || [];
          for (var i = 0; i < list.length; i += 1) list[i](ev);
        };
        function URL(raw, base) {
          var str = String(raw);
          var bm = String(base || 'https://box.example.ts.net/imp/').match(/^(https?:\\/\\/[^/?#]+)([^?#]*)/i);
          this.origin = bm[1];
          this.pathname = str.charAt(0) === '/' ? str.split(/[?#]/)[0] : ((bm[2] || '/').replace(/[^/]*$/, '') + str).split(/[?#]/)[0];
        }
        function SharedWorker() { this.port = new EventTarget(); }
        var document = { addEventListener: function() {} };
        var window = new EventTarget();
        window.location = { origin: 'https://box.example.ts.net', pathname: '/imp/', href: 'https://box.example.ts.net/imp/' };
        window.SharedWorker = SharedWorker;
        window.webkit = { messageHandlers: { impHost: { postMessage: function(m) { __demoPosts.push(m); return Promise.resolve({}); } } } };
        window.top = window;
        window.self = window;
        """)
        _ = demoCtx.evaluateScript(demoScript)
        _ = demoCtx.evaluateScript("""
        var dsw = new window.SharedWorker('/imp/dist/sse_worker.js');
        dsw.port.dispatchEvent({ type: 'message', data: { type: 'chrome_summary', summary: { store_id: 'default', active_tasks: 3 } } });
        """)
        XCTAssertNil(demoCtx.exception)
        XCTAssertEqual(demoCtx.evaluateScript("__demoPosts.length")?.toInt32(), 0)
        XCTAssertTrue(demoCtx.evaluateScript("window.SharedWorker === SharedWorker")?.toBool() == true)
    }
    #endif

    func testLiveActivityDeepLinkRouterAndWorkbenchEntryURLs() throws {
        let handshake = CachedHandshake(
            protocolVersion: 1,
            minProtocolVersion: 1,
            uiVersion: "0.0.1640",
            authModes: ["pairing"],
            capabilities: []
        )
        let pairingA = "11111111-1111-4111-8111-111111111111"
        let pairingB1 = "22222222-2222-4222-8222-222222222222"
        let pairingB2 = "33333333-3333-4333-8333-333333333333"
        let pairingUnsafe = "44444444-4444-4444-8444-444444444444"
        let instA = SavedInstance(
            pairingId: pairingA,
            instanceId: "inst-alpha",
            baseURL: "https://alpha.example.ts.net",
            displayName: "Alpha",
            handshake: handshake
        )
        let instB1 = SavedInstance(
            pairingId: pairingB1,
            instanceId: "inst-shared",
            baseURL: "https://shared-a.example.ts.net",
            displayName: "Shared A",
            handshake: handshake
        )
        let instB2 = SavedInstance(
            pairingId: pairingB2,
            instanceId: "inst-shared",
            baseURL: "https://shared-b.example.ts.net",
            displayName: "Shared B",
            handshake: handshake
        )
        let unsafeId = "demo"
        let instUnsafe = SavedInstance(
            pairingId: pairingUnsafe,
            instanceId: unsafeId,
            baseURL: "https://legacy.example.ts.net",
            displayName: "Legacy",
            handshake: handshake
        )
        let registry = InstanceRegistry(instances: [instA, instB1, instB2, instUnsafe])

        // 1. Demo deep links: open when inactive (never routing to a paired instance named "demo"),
        //    navigate in-place when active.
        let demoURL = try XCTUnwrap(URL(string: "impromptu://open?instance=demo&view=needs_you&channel=sudoku"))
        let expectedDemoRoute = try InstanceRoute(view: "needs_you", channel: "sudoku", thread: nil)
        let expectedDemoLink = try LiveActivityDeepLink.parse(demoURL)
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                demoURL,
                registry: registry,
                activePairingId: pairingA,
                isDemoActive: false
            ),
            .openDemo(link: expectedDemoLink, route: expectedDemoRoute)
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                demoURL,
                registry: registry,
                activePairingId: nil,
                isDemoActive: true
            ),
            .navigateActiveDemo(link: expectedDemoLink, route: expectedDemoRoute)
        )

        // 2. Single paired instance: navigates in-place when active, opens when inactive or in Demo Mode.
        let alphaURL = try XCTUnwrap(URL(string: "impromptu://open?instance=inst-alpha&view=flywheel"))
        let alphaLink = try LiveActivityDeepLink.parse(alphaURL)
        let alphaRoute = try InstanceRoute(view: "flywheel")
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                alphaURL,
                registry: registry,
                activePairingId: pairingA.uppercased(),
                isDemoActive: false
            ),
            .navigateActiveInstance(pairingId: pairingA, link: alphaLink, route: alphaRoute)
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                alphaURL,
                registry: registry,
                activePairingId: pairingA,
                isDemoActive: true
            ),
            .openInstance(instance: instA, link: alphaLink, route: alphaRoute)
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                alphaURL,
                registry: registry,
                activePairingId: pairingB1,
                isDemoActive: false
            ),
            .openInstance(instance: instA, link: alphaLink, route: alphaRoute)
        )

        // 3. Multi-pairing instance: navigates active pairing directly, prompts chooser when neither is active.
        let sharedURL = try XCTUnwrap(URL(string: "impromptu://open?instance=inst-shared&view=diff"))
        let sharedLink = try LiveActivityDeepLink.parse(sharedURL)
        let sharedRoute = try InstanceRoute(view: "diff")
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                sharedURL,
                registry: registry,
                activePairingId: pairingB2,
                isDemoActive: false
            ),
            .navigateActiveInstance(pairingId: pairingB2, link: sharedLink, route: sharedRoute)
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                sharedURL,
                registry: registry,
                activePairingId: nil,
                isDemoActive: false
            ),
            .chooseInstance(candidates: [instB1, instB2], link: sharedLink, route: sharedRoute)
        )

        // 4. Reserved "workspace" fallback resolves strictly when active live owner had a non-safe instanceId.
        let fallbackURL = try XCTUnwrap(URL(string: "impromptu://open?instance=workspace&view=tasks"))
        let fallbackLink = try LiveActivityDeepLink.parse(fallbackURL)
        let fallbackRoute = try InstanceRoute(view: "tasks")
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                fallbackURL,
                registry: registry,
                activePairingId: nil,
                activeLiveOwnerInstanceId: nil,
                isDemoActive: false
            ),
            .rejected
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                fallbackURL,
                registry: registry,
                activePairingId: nil,
                activeLiveOwnerInstanceId: "inst-alpha",
                isDemoActive: false
            ),
            .rejected
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(
                fallbackURL,
                registry: registry,
                activePairingId: nil,
                activeLiveOwnerInstanceId: unsafeId,
                isDemoActive: false
            ),
            .openInstance(instance: instUnsafe, link: fallbackLink, route: fallbackRoute)
        )

        // 5. Untrusted schemes, non-allowlisted views, unknown instances, and spoofed instance=demo fail closed,
        //    and IncomingImpromptuURL.classify never lets rejected `impromptu://open` URLs fall through to
        //    the looser legacy `ImpromptuURI.open` grammar (while preserving `pair` and `auth/callback`).
        let fakeTokenChannel = "ghp_" + String(repeating: "A", count: 36)
        let rejectedOpen = [
            "impromptu://open?instance=inst-alpha&view=settings",
            "impromptu://open?instance=inst-alpha&view=admin",
            "impromptu://open?instance=demo&view=settings",
            "impromptu://open?instance=demo&view=tasks&url=https://evil.example",
            "impromptu://open?instance=inst-alpha&view=tasks&extra=1",
            "impromptu://open?instance=inst-alpha&view=tasks#frag",
            "impromptu://open:8080?instance=inst-alpha&view=tasks",
            "impromptu://open?instance=inst-alpha&view=chat&channel=..",
            "impromptu://open?instance=inst-alpha&view=chat&channel=.hidden",
            "impromptu://open?instance=inst-alpha&view=chat&thread=..",
            "impromptu://open?instance=inst-alpha&view=chat&channel=\(fakeTokenChannel)",
            "impromptu://open?demo=1&view=tasks",
        ]
        for raw in rejectedOpen {
            let url = try XCTUnwrap(URL(string: raw), "Expected parseable URL for \(raw)")
            XCTAssertNil(
                IncomingImpromptuURL.classify(url),
                "Expected IncomingImpromptuURL.classify to fail closed for \(raw)"
            )
        }
        // Prove that legacy `ImpromptuURI.parse` WOULD have accepted these disallowed `open` URLs,
        // and `IncomingImpromptuURL.classify` explicitly blocks the fallthrough.
        XCTAssertNotNil(try? ImpromptuURI.parse("impromptu://open?instance=inst-alpha&view=settings"))
        XCTAssertNotNil(try? ImpromptuURI.parse("impromptu://open?instance=inst-alpha&view=chat&channel=.."))
        let validPairRaw = "impromptu://pair?v=1&url=https://alpha.example.ts.net&code=ABCD-2345"
        XCTAssertEqual(
            IncomingImpromptuURL.classify(try XCTUnwrap(URL(string: validPairRaw))),
            .pair(rawURI: validPairRaw)
        )
        XCTAssertEqual(
            IncomingImpromptuURL.classify(
                try XCTUnwrap(URL(string: "impromptu://auth/callback?code=abc&state=st-1"))
            ),
            .authCallback
        )
        XCTAssertEqual(
            IncomingImpromptuURL.classify(alphaURL),
            .openLiveActivity(alphaLink)
        )

        let rejected = [
            "https://evil.example/open?instance=demo&view=tasks",
            "javascript:alert(1)",
            "impromptu://pair?url=https://alpha.example.ts.net&code=123456",
            "impromptu://open?instance=unknown-server&view=tasks",
        ] + rejectedOpen
        for raw in rejected {
            if let url = URL(string: raw) {
                XCTAssertEqual(
                    LiveActivityDeepLinkRouter.resolve(
                        url,
                        registry: registry,
                        activePairingId: pairingA,
                        isDemoActive: false
                    ),
                    .rejected,
                    "Expected rejected for \(raw)"
                )
            }
        }

        // 6. Workbench entry URLs stay strictly on the trusted server origin + basePath.
        let proxied = try NormalizedServerURL.parse("https://alpha.example.ts.net/imp")
        let needsYouURL = try XCTUnwrap(
            LiveActivityDeepLinkRouter.workbenchEntryURL(for: proxied, link: expectedDemoLink)
        )
        XCTAssertEqual(
            needsYouURL.absoluteString,
            "https://alpha.example.ts.net/imp/?view=tasks&tab=global&filter=needs_you"
        )
        XCTAssertTrue(proxied.allowsImpHost(for: needsYouURL))

        let threadLink = try LiveActivityDeepLink(
            target: .instance("inst-alpha"),
            view: .needsYou,
            channel: "ops",
            thread: "post-99"
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.workbenchEntryURL(for: proxied, link: threadLink)?.absoluteString,
            "https://alpha.example.ts.net/imp/?view=chat&channel=ops&thread=post-99"
        )
        let mainChat = try LiveActivityDeepLink(
            target: .demo,
            view: .chat,
            channel: "main",
            thread: nil
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.workbenchEntryURL(for: proxied, link: mainChat)?.absoluteString,
            "https://alpha.example.ts.net/imp/?view=chat"
        )
        let demoServer = try NormalizedServerURL.parse("http://127.0.0.1:49152", requireExplicitScheme: true)
        for view in [LiveActivityView.tasks, .flywheel, .diff] {
            let link = try LiveActivityDeepLink(target: .demo, view: view)
            let entry = try XCTUnwrap(LiveActivityDeepLinkRouter.workbenchEntryURL(for: demoServer, link: link))
            XCTAssertEqual(entry.absoluteString, "http://127.0.0.1:49152/?view=\(view.rawValue)")
            XCTAssertTrue(demoServer.allowsImpHost(for: entry))
        }
    }

    func testStoreDeepLinkParsingAndRouting() throws {
        let baseHandshake = CachedHandshake(
            protocolVersion: 1,
            minProtocolVersion: 1,
            uiVersion: "0.0.2669",
            authModes: ["pairing"],
            capabilities: []
        )
        let teamHandshake = CachedHandshake(
            protocolVersion: 1,
            minProtocolVersion: 1,
            uiVersion: "0.0.2669",
            authModes: ["pairing"],
            capabilities: [],
            storeApiPrefix: "/stores/team-core/api/v1"
        )
        let pairingA = "11111111-1111-4111-8111-111111111111"
        let pairingB = "22222222-2222-4222-8222-222222222222"
        let instA = SavedInstance(
            pairingId: pairingA,
            instanceId: "inst-alpha",
            baseURL: "https://alpha.example.ts.net",
            displayName: "Alpha",
            handshake: baseHandshake
        )
        let instTeam = SavedInstance(
            pairingId: pairingB,
            instanceId: "inst-alpha",
            baseURL: "https://alpha.example.ts.net",
            displayName: "Team Core",
            handshake: teamHandshake
        )
        let registry = InstanceRegistry(instances: [instA, instTeam])

        // Instance-less `impromptu://open?store=team-core` defaults to `chat` and narrows to the
        // pairing mounted at `/stores/team-core` even when another pairing is foregrounded.
        let storeOnlyURL = try XCTUnwrap(URL(string: "impromptu://open?store=team-core"))
        let expectedRoute = try InstanceRoute(view: "chat", channel: nil, thread: nil, store: "team-core")
        XCTAssertEqual(IncomingImpromptuURL.classify(storeOnlyURL), .openStore(route: expectedRoute))
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolveStoreRoute(expectedRoute, registry: registry, activePairingId: pairingA),
            .openInstance(instance: instTeam, route: expectedRoute)
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolveStoreRoute(expectedRoute, registry: registry, activePairingId: pairingB),
            .navigateActiveInstance(pairingId: pairingB, route: expectedRoute)
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolveStoreRoute(expectedRoute, registry: .empty, activePairingId: nil),
            .rejected
        )

        // When no pairing is specifically mounted at `/stores/other-space`, prefer active slot,
        // else prompt when multiple saved servers exist.
        let otherRoute = try InstanceRoute(view: "tasks", channel: nil, thread: nil, store: "other-space")
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolveStoreRoute(otherRoute, registry: registry, activePairingId: pairingA),
            .navigateActiveInstance(pairingId: pairingA, route: otherRoute)
        )
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolveStoreRoute(otherRoute, registry: registry, activePairingId: nil),
            .chooseInstance(candidates: [instA, instTeam], route: otherRoute)
        )

        // Instance-scoped `impromptu://open?instance=inst-alpha&store=team-core&view=tasks`
        // preserves `store` in both the resolved route and canonical Workbench query items.
        let scopedURL = try XCTUnwrap(URL(string: "impromptu://open?instance=inst-alpha&store=team-core&view=tasks"))
        let scopedLink = try LiveActivityDeepLink.parse(scopedURL)
        XCTAssertEqual(scopedLink.store, "team-core")
        XCTAssertEqual(IncomingImpromptuURL.classify(scopedURL), .openLiveActivity(scopedLink))
        let scopedRoute = try InstanceRoute(view: "tasks", channel: nil, thread: nil, store: "team-core")
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.resolve(scopedURL, registry: registry, activePairingId: nil, isDemoActive: false),
            .openInstance(instance: instTeam, link: scopedLink, route: scopedRoute)
        )
        let server = try NormalizedServerURL.parse("https://alpha.example.ts.net/imp")
        XCTAssertEqual(
            LiveActivityDeepLinkRouter.workbenchEntryURL(for: server, link: scopedLink)?.absoluteString,
            "https://alpha.example.ts.net/imp/?store=team-core&view=tasks"
        )

        // Malformed stores, disallowed views, fragments, and extra query keys fail closed.
        for bad in [
            "impromptu://open?store=",
            "impromptu://open?store=..",
            "impromptu://open?store=../etc",
            "impromptu://open?store=all",
            "impromptu://open?store=Team-Core",
            "impromptu://open?store=team-core&view=settings",
            "impromptu://open?store=team-core&extra=1",
            "impromptu://open?store=team-core#frag",
            "impromptu://open?store=team-core&store=other",
            "impromptu://open?instance=inst-alpha&store=..&view=chat",
        ] {
            let url = try XCTUnwrap(URL(string: bad))
            XCTAssertNil(IncomingImpromptuURL.classify(url), "Expected nil for \(bad)")
        }
    }
}

private final class ObservedTokensBox: @unchecked Sendable {
    private let lock = NSLock()
    private var items: [String] = []

    func append(_ value: String) {
        lock.lock()
        items.append(value)
        lock.unlock()
    }

    func values() -> [String] {
        lock.lock()
        defer { lock.unlock() }
        return items
    }
}

/// Async-gateable `LiveActivityDriving` fake exercising true Swift actor suspension/reentrancy.
private final class SuspendingLiveActivityDriver: LiveActivityDriving, @unchecked Sendable {
    private let lock = NSLock()
    private var enabled = true
    private var seq = 1
    private var live: Set<String> = []
    private var ended: [String] = []

    private var gateNextStart = false
    private var pendingStartId: String?
    private var startContinuation: CheckedContinuation<Void, Never>?
    private var startArrivedContinuation: CheckedContinuation<Void, Never>?

    private var gateNextUpdate = false
    private var updateSuspended = false
    private var updateContinuation: CheckedContinuation<Void, Never>?
    private var updateArrivedContinuation: CheckedContinuation<Void, Never>?

    private func withLock<T>(_ body: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return body()
    }

    func isSupported() -> Bool { true }

    func areActivitiesEnabled() -> Bool {
        withLock { enabled }
    }

    func setEnabled(_ value: Bool) {
        withLock { enabled = value }
    }

    func armNextStartGate() {
        withLock { gateNextStart = true }
    }

    func waitUntilStartSuspended() async {
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            let ready = withLock { () -> Bool in
                if pendingStartId != nil {
                    return true
                }
                startArrivedContinuation = cont
                return false
            }
            if ready { cont.resume() }
        }
    }

    @discardableResult
    func releaseNextStart() -> String {
        let (id, cont) = withLock { () -> (String, CheckedContinuation<Void, Never>?) in
            let currentId = pendingStartId ?? ""
            pendingStartId = nil
            let c = startContinuation
            startContinuation = nil
            return (currentId, c)
        }
        cont?.resume()
        return id
    }

    func armNextUpdateGate() {
        withLock { gateNextUpdate = true }
    }

    func waitUntilUpdateSuspended() async {
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            let ready = withLock { () -> Bool in
                if updateSuspended {
                    return true
                }
                updateArrivedContinuation = cont
                return false
            }
            if ready { cont.resume() }
        }
    }

    func releaseNextUpdate() {
        let cont = withLock { () -> CheckedContinuation<Void, Never>? in
            updateSuspended = false
            let c = updateContinuation
            updateContinuation = nil
            return c
        }
        cont?.resume()
    }

    func start(
        attributes: ImpromptuActivityAttributes,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async throws -> String {
        let (id, shouldGate) = withLock { () -> (String, Bool) in
            let id = "susp-\(seq)"
            seq += 1
            live.insert(id)
            let gate = gateNextStart
            gateNextStart = false
            return (id, gate)
        }
        if shouldGate {
            await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
                let arrived = withLock { () -> CheckedContinuation<Void, Never>? in
                    pendingStartId = id
                    startContinuation = cont
                    let a = startArrivedContinuation
                    startArrivedContinuation = nil
                    return a
                }
                arrived?.resume()
            }
        }
        return id
    }

    func update(
        activityId: String,
        state: ImpromptuActivityAttributes.ContentState,
        staleDate: Date?,
        relevanceScore: Double
    ) async -> Bool {
        let shouldGate = withLock { () -> Bool in
            let gate = gateNextUpdate
            gateNextUpdate = false
            return gate
        }
        if shouldGate {
            await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
                let arrived = withLock { () -> CheckedContinuation<Void, Never>? in
                    updateSuspended = true
                    updateContinuation = cont
                    let a = updateArrivedContinuation
                    updateArrivedContinuation = nil
                    return a
                }
                arrived?.resume()
            }
        }
        return withLock { live.contains(activityId) }
    }

    func end(
        activityId: String,
        finalState: ImpromptuActivityAttributes.ContentState?,
        dismissal: LiveActivityDismissal
    ) async {
        withLock {
            _ = live.remove(activityId)
            ended.append(activityId)
        }
    }

    func endAllStale(excludingActivityId: String?) async {
        withLock {
            let victims = live.filter { $0 != excludingActivityId }
            for id in victims {
                _ = live.remove(id)
                ended.append(id)
            }
        }
    }

    func liveActivityIds() -> Set<String> {
        withLock { live }
    }

    func endedActivityIds() -> [String] {
        withLock { ended }
    }
}

private func XCTAssertThrowsErrorAsync(
    file: StaticString = #filePath,
    line: UInt = #line,
    _ operation: () async throws -> Void
) async {
    do {
        try await operation()
        XCTFail("Expected async operation to throw an error", file: file, line: line)
    } catch {
        // Expected.
    }
}
