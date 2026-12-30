import Foundation
#if canImport(Darwin)
import Darwin
#endif
#if canImport(JavaScriptCore)
import JavaScriptCore
#endif
import XCTest
@testable import ImpromptuIOSCore

final class NativeIntakeTests: XCTestCase {
    private var tempDirs: [URL] = []

    override func tearDown() {
        for dir in tempDirs {
            try? FileManager.default.removeItem(at: dir)
        }
        tempDirs.removeAll()
        super.tearDown()
    }

    private func makeTempDir(_ label: String = "intake") throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("imp-\(label)-\(UUID().uuidString.lowercased())", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        tempDirs.append(dir)
        return dir
    }

    private func assertShareError<T>(
        _ expression: @autoclosure () throws -> T,
        _ expected: ShareIntakeError,
        file: StaticString = #filePath,
        line: UInt = #line
    ) {
        do {
            _ = try expression()
            XCTFail("Expected \(expected), but succeeded", file: file, line: line)
        } catch let err as ShareIntakeError {
            XCTAssertEqual(err, expected, file: file, line: line)
        } catch {
            XCTFail("Expected ShareIntakeError \(expected), got \(error)", file: file, line: line)
        }
    }

    // MARK: - Shortcuts & URLs

    func testShortcutItemTypesAndColdLaunchDeduplication() throws {
        XCTAssertEqual(NativeShortcutAction.record.shortcutItemType(), "is.suo.impromptu.shortcut.record")
        XCTAssertEqual(NativeShortcutAction.capture.shortcutItemType(), "is.suo.impromptu.shortcut.capture")
        XCTAssertEqual(NativeShortcutAction.search.shortcutItemType(), "is.suo.impromptu.shortcut.search")
        XCTAssertEqual(NativeShortcutAction.record.title, "Start Recording")
        XCTAssertEqual(NativeShortcutAction.capture.title, "Quick Capture")
        XCTAssertEqual(NativeShortcutAction.search.title, "Search")
        XCTAssertEqual(NativeShortcutAction.record.symbolName, "mic.fill")
        XCTAssertEqual(NativeShortcutAction.capture.symbolName, "square.and.pencil")
        XCTAssertEqual(NativeShortcutAction.search.symbolName, "magnifyingglass")

        XCTAssertEqual(NativeShortcutAction.fromShortcutItemType("is.suo.impromptu.shortcut.record"), .record)
        XCTAssertEqual(NativeShortcutAction.fromShortcutItemType("is.suo.impromptu.shortcut.capture"), .capture)
        XCTAssertEqual(NativeShortcutAction.fromShortcutItemType("is.suo.impromptu.shortcut.search"), .search)
        XCTAssertEqual(
            NativeShortcutAction.fromShortcutItemType(
                "org.example.fork.shortcut.record",
                bundleIdentifier: "org.example.fork"
            ),
            .record
        )
        XCTAssertNil(NativeShortcutAction.fromShortcutItemType("org.example.fork.shortcut.record"))
        XCTAssertNil(NativeShortcutAction.fromShortcutItemType("is.suo.impromptu.shortcut.delete"))
        XCTAssertNil(NativeShortcutAction.fromShortcutItemType("is.suo.impromptu.shortcut.RECORD"))
        XCTAssertNil(NativeShortcutAction.fromShortcutItemType("record", bundleIdentifier: "   "))

        // Cold-launch resolution yields at most one action when both launchOptions and connectionOptions fire.
        XCTAssertEqual(
            NativeShortcutAction.resolveColdLaunch(
                connectionShortcutType: "is.suo.impromptu.shortcut.record",
                launchShortcutType: "is.suo.impromptu.shortcut.record"
            ),
            .record
        )
        XCTAssertEqual(
            NativeShortcutAction.resolveColdLaunch(
                connectionShortcutType: "is.suo.impromptu.shortcut.search",
                launchShortcutType: "is.suo.impromptu.shortcut.record"
            ),
            .search
        )
        XCTAssertEqual(
            NativeShortcutAction.resolveColdLaunch(
                connectionShortcutType: nil,
                launchShortcutType: "is.suo.impromptu.shortcut.capture"
            ),
            .capture
        )
        XCTAssertNil(
            NativeShortcutAction.resolveColdLaunch(
                connectionShortcutType: "is.suo.impromptu.shortcut.unknown",
                launchShortcutType: nil
            )
        )

        XCTAssertEqual(
            try NativeAction.shortcut(.record).toJSONValue().encodeString(),
            #"{"action":"record","type":"shortcut"}"#
        )
    }

    func testStrictActionAndShareURLClassification() throws {
        for (raw, expected) in [
            ("impromptu://action/record", NativeShortcutAction.record),
            ("IMPROMPTU://ACTION/capture", NativeShortcutAction.capture),
            ("impromptu://action/search", NativeShortcutAction.search),
        ] {
            let url = try XCTUnwrap(URL(string: raw))
            XCTAssertEqual(IncomingImpromptuURL.classify(url), .shortcut(expected), raw)
        }

        let upperId = "550E8400-E29B-41D4-A716-446655440000"
        let lowerId = upperId.lowercased()
        let built = try XCTUnwrap(ShareIntakeURL.make(id: upperId))
        XCTAssertEqual(built.absoluteString, "impromptu://share?id=\(lowerId)")
        XCTAssertNil(ShareIntakeURL.make(id: "not-a-uuid"))
        XCTAssertEqual(
            IncomingImpromptuURL.classify(try XCTUnwrap(URL(string: "impromptu://share?id=\(upperId)"))),
            .share(id: lowerId)
        )
        XCTAssertEqual(
            IncomingImpromptuURL.classify(try XCTUnwrap(URL(string: "impromptu://share/?id=\(lowerId)"))),
            .share(id: lowerId)
        )

        let rejected = [
            "impromptu://action/record/",
            "impromptu://action/record?auto=1",
            "impromptu://action/record#frag",
            "impromptu://action:8080/record",
            "impromptu://action:/record",
            "impromptu://user@action/record",
            "impromptu://@action/record",
            "impromptu://action/%72ecord",
            "impromptu://action/../record",
            "impromptu://action/unknown",
            "https://action/record",
            "impromptu://share",
            "impromptu://share?id=",
            "impromptu://share?id=../../etc/passwd",
            // UUIDv1 (version nibble 1, not 4)
            "impromptu://share?id=550e8400-e29b-11d4-a716-446655440000",
            "impromptu://share?id=\(lowerId)&extra=1",
            "impromptu://share?id=\(lowerId)&id=\(lowerId)",
            "impromptu://share?id=\(lowerId)#frag",
            "impromptu://share/extra?id=\(lowerId)",
            "impromptu://share:443?id=\(lowerId)",
            "impromptu://user:pass@share?id=\(lowerId)",
            "impromptu://share?id=550e8400%2De29b-41d4-a716-446655440000",
        ]
        for raw in rejected {
            guard let url = URL(string: raw) else { continue }
            XCTAssertNil(IncomingImpromptuURL.classify(url), "Expected nil for \(raw)")
        }
    }

    // MARK: - App Group Resolution & Sanitizer

    func testMissingOrMalformedAppGroupFailsGracefully() throws {
        XCTAssertEqual(
            ShareInboxStore.resolveAppGroupURL(appGroupIdentifier: "group.is.suo.impromptu", containerLookup: { _ in nil }),
            .failure(.appGroupUnavailable("group.is.suo.impromptu"))
        )
        XCTAssertEqual(
            ShareInboxStore.resolveAppGroupURL(appGroupIdentifier: "$(IMP_APP_GROUP_IDENTIFIER)", containerLookup: { _ in
                XCTFail("Should not query unexpanded build variable")
                return nil
            }),
            .failure(.appGroupUnavailable("$(IMP_APP_GROUP_IDENTIFIER)"))
        )
        XCTAssertEqual(
            ShareInboxStore.resolveAppGroupURL(appGroupIdentifier: "is.suo.impromptu", containerLookup: { _ in nil }),
            .failure(.appGroupUnavailable("is.suo.impromptu"))
        )

        let base = try makeTempDir("group")
        let resolved = try ShareInboxStore.resolveAppGroupURL(
            appGroupIdentifier: "group.is.suo.impromptu",
            containerLookup: { _ in base }
        ).get()
        XCTAssertTrue(resolved.path.hasSuffix("/Library/Application Support/ImpromptuShares"))
    }

    func testFilenameMIMETitleAndURLSanitization() throws {
        XCTAssertEqual(ShareSanitizer.sanitizeFilename("../../evil.pdf", fallbackIndex: 1), "evil.pdf")
        XCTAssertEqual(ShareSanitizer.sanitizeFilename("..\\..\\evil.TXT", fallbackIndex: 1), "evil.txt")
        XCTAssertEqual(ShareSanitizer.sanitizeFilename("folder:sub:note.md", fallbackIndex: 1), "note.md")
        XCTAssertEqual(ShareSanitizer.sanitizeFilename("../..", fallbackIndex: 3, fallbackExtension: "jpg"), "attachment-3.jpg")
        XCTAssertEqual(ShareSanitizer.sanitizeFilename(".hidden", fallbackIndex: 1), "hidden")
        XCTAssertEqual(ShareSanitizer.sanitizeFilename("IMG_0001", fallbackIndex: 1, fallbackExtension: "heic"), "IMG_0001.heic")
        XCTAssertEqual(ShareSanitizer.sanitizeFilename("a\u{0000}b\u{202E}c..d.png", fallbackIndex: 1), "abc.d.png")
        XCTAssertEqual(ShareSanitizer.sanitizeFilename(nil, fallbackIndex: 2, fallbackExtension: "m4a"), "attachment-2.m4a")

        let longEmoji = String(repeating: "🎙️", count: 40) + ".m4a"
        let clipped = ShareSanitizer.sanitizeFilename(longEmoji, fallbackIndex: 1)
        XCTAssertLessThanOrEqual(clipped.utf8.count, NativeIntakeLimits.maxFilenameBytes)
        XCTAssertTrue(clipped.hasSuffix(".m4a"))
        XCTAssertNoThrow(try ShareSanitizer.validateRelativePath(clipped))

        for bad in ["", ".", "..", "../a", "a/b", "a\\b", "a:b", ".env", "foo.", "foo..bar", " a.txt", "a\nb", "a\u{202E}b",
                    String(repeating: "x", count: NativeIntakeLimits.maxFilenameBytes + 1)] {
            XCTAssertThrowsError(try ShareSanitizer.validateRelativePath(bad), "Expected reject for \(bad)")
        }

        var used = Set<String>()
        XCTAssertEqual(ShareSanitizer.makeUniqueFilename("photo.jpg", usedLowercased: &used), "photo.jpg")
        XCTAssertEqual(ShareSanitizer.makeUniqueFilename("PHOTO.jpg", usedLowercased: &used), "PHOTO-2.jpg")
        XCTAssertEqual(ShareSanitizer.makeUniqueFilename("photo.jpg", usedLowercased: &used), "photo-3.jpg")

        XCTAssertEqual(ShareSanitizer.sanitizeIncomingMIME("Text/Plain; charset=utf-8"), "text/plain")
        XCTAssertEqual(ShareSanitizer.sanitizeIncomingMIME("audio/mp4"), "audio/mp4")
        XCTAssertEqual(ShareSanitizer.sanitizeIncomingMIME("image/*"), "application/octet-stream")
        XCTAssertEqual(ShareSanitizer.sanitizeIncomingMIME("bogus/type"), "application/octet-stream")
        XCTAssertEqual(ShareSanitizer.sanitizeIncomingMIME(nil), "application/octet-stream")
        XCTAssertThrowsError(try ShareSanitizer.validateMIME("text/*"))
        XCTAssertThrowsError(try ShareSanitizer.validateMIME("text/plain; charset=utf-8"))

        XCTAssertEqual(ShareSanitizer.sanitizeTitle("  Hello\nWorld\u{202E}  "), "Hello World")
        XCTAssertNil(ShareSanitizer.sanitizeTitle("   \n\t  "))
        let longTitle = try XCTUnwrap(ShareSanitizer.sanitizeTitle(String(repeating: "é", count: 400)))
        XCTAssertLessThanOrEqual(longTitle.utf8.count, NativeIntakeLimits.maxTitleBytes)

        let standalone = try XCTUnwrap(ShareSanitizer.extractURL(from: "  https://example.com/a?b=1  "))
        XCTAssertEqual(standalone.url, "https://example.com/a?b=1")
        XCTAssertNil(standalone.remainingText)

        let embedded = try XCTUnwrap(ShareSanitizer.extractURL(from: "Read https://en.wikipedia.org/wiki/Swift_(bird)."))
        XCTAssertEqual(embedded.url, "https://en.wikipedia.org/wiki/Swift_(bird)")
        XCTAssertEqual(embedded.remainingText, "Read https://en.wikipedia.org/wiki/Swift_(bird).")
        XCTAssertNil(ShareSanitizer.extractURL(from: "javascript:alert(1)"))
        XCTAssertNil(ShareSanitizer.extractURL(from: "file:///etc/passwd"))
        XCTAssertNil(ShareSanitizer.extractURL(from: "https://user:pass@example.com/secret"))
    }

    // MARK: - ShareInboxStore Staging, Bounds, Security & Cleanup

    func testMixedSafariAndMultiFileStreamingAndChunkedRead() throws {
        let root = try makeTempDir("inbox")
        let srcDir = try makeTempDir("src")
        let store = ShareInboxStore(rootURL: root)

        // > 64 KiB so streaming spans multiple copy chunks.
        let photoBytes = Data((0..<150_000).map { UInt8($0 % 251) })
        let photoURL = srcDir.appendingPathComponent("photo.jpg")
        try photoBytes.write(to: photoURL)

        let audioBytes = Data((0..<4_096).map { UInt8(($0 * 7) % 256) })
        let audioURL = srcDir.appendingPathComponent("memo.m4a")
        try audioBytes.write(to: audioURL)

        let emptyURL = srcDir.appendingPathComponent("empty.pdf")
        try Data().write(to: emptyURL)

        let nowMs: Int64 = 1_800_000_000_000
        let session = try store.beginStaging(nowMs: nowMs)
        session.setTitleIfAbsent("Great Article")
        XCTAssertTrue(session.setURLIfAbsent("https://example.com/post"))
        XCTAssertFalse(session.setURLIfAbsent("https://example.com/second"))
        try session.appendText("Selected excerpt")

        let item1 = try session.stageFile(from: photoURL, suggestedName: "../../photo.jpg", mimeType: "image/jpeg")
        let item2 = try session.stageFile(from: photoURL, suggestedName: "photo.jpg", mimeType: "image/jpeg")
        let item3 = try session.stageFile(from: audioURL, suggestedName: "Voice Memo", mimeType: "audio/x-m4a")
        let item4 = try session.stageFile(from: emptyURL, suggestedName: "empty.pdf", mimeType: "application/pdf")

        XCTAssertEqual(item1.name, "photo.jpg")
        XCTAssertEqual(item1.path, "photo.jpg")
        XCTAssertEqual(item2.path, "photo-2.jpg")
        XCTAssertEqual(item3.path, "Voice Memo.m4a")
        XCTAssertEqual(item4.size, 0)

        let committed = try session.commit()
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.stagingDirectoryURL(for: committed.id).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: store.manifestURL(for: committed.id).path))

        let loaded = try store.loadShare(id: committed.id.uppercased(), nowMs: nowMs + 1_000)
        XCTAssertEqual(loaded, committed)

        // Canonical wire shape omits internal v and createdAtMs.
        let wire = try XCTUnwrap(NativeAction.share(loaded).toJSONValue().objectValue)
        XCTAssertEqual(Set(wire.keys), ["type", "id", "title", "url", "text", "items"])
        XCTAssertEqual(wire["type"]?.stringValue, "share")
        XCTAssertEqual(wire["id"]?.stringValue, committed.id)

        // Chunked read reassembles photo byte-for-byte.
        var reassembled = Data()
        var offset: Int64 = 0
        while true {
            let chunk = try store.readShareItem(
                id: committed.id,
                path: "photo.jpg",
                offset: offset,
                length: 65_536,
                nowMs: nowMs + 1_000
            )
            XCTAssertEqual(chunk.mime, "image/jpeg")
            XCTAssertEqual(chunk.name, "photo.jpg")
            XCTAssertEqual(chunk.size, Int64(photoBytes.count))
            let decoded = try XCTUnwrap(Data(base64Encoded: chunk.base64))
            XCTAssertEqual(decoded.count, chunk.bytesRead)
            reassembled.append(decoded)
            offset += Int64(chunk.bytesRead)
            if chunk.eof { break }
        }
        XCTAssertEqual(reassembled, photoBytes)

        // offset == size and 0-byte file return empty EOF chunk.
        let atEnd = try store.readShareItem(id: committed.id, path: "photo.jpg", offset: Int64(photoBytes.count), nowMs: nowMs)
        XCTAssertEqual(atEnd.base64, "")
        XCTAssertEqual(atEnd.bytesRead, 0)
        XCTAssertTrue(atEnd.eof)
        let emptyChunk = try store.readShareItem(id: committed.id, path: "empty.pdf", offset: 0, nowMs: nowMs)
        XCTAssertEqual(emptyChunk.bytesRead, 0)
        XCTAssertTrue(emptyChunk.eof)

        // Out-of-range, traversal, and unlisted file rejected.
        XCTAssertThrowsError(try store.readShareItem(id: committed.id, path: "photo.jpg", offset: Int64(photoBytes.count) + 1, nowMs: nowMs))
        XCTAssertThrowsError(try store.readShareItem(id: committed.id, path: "photo.jpg", offset: -1, nowMs: nowMs))
        XCTAssertThrowsError(try store.readShareItem(id: committed.id, path: "photo.jpg", offset: 0, length: 0, nowMs: nowMs))
        XCTAssertThrowsError(try store.readShareItem(id: committed.id, path: "photo.jpg", offset: 0, length: NativeIntakeLimits.maxReadChunkBytes + 1, nowMs: nowMs))
        assertShareError(
            try store.readShareItem(id: committed.id, path: "../share-\(committed.id).json", nowMs: nowMs),
            .invalidPath("../share-\(committed.id).json")
        )
        let unlisted = store.itemsDirectoryURL(for: committed.id).appendingPathComponent("sneaky.txt")
        try Data("nope".utf8).write(to: unlisted)
        assertShareError(
            try store.readShareItem(id: committed.id, path: "sneaky.txt", nowMs: nowMs),
            .itemNotFound("sneaky.txt")
        )

        // Idempotent clearShare.
        XCTAssertTrue(try store.clearShare(id: committed.id))
        XCTAssertFalse(try store.clearShare(id: committed.id))
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.manifestURL(for: committed.id).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.itemsDirectoryURL(for: committed.id).path))
    }

    func testURLOnlyAndOverflowTextStaging() throws {
        let root = try makeTempDir("text")
        let store = ShareInboxStore(rootURL: root)
        let nowMs: Int64 = 1_800_000_000_000

        // Standalone URL in text moves into `url`, omits `text`, and creates no empty items dir.
        let s1 = try store.beginStaging(nowMs: nowMs)
        try s1.appendText("https://example.com/only")
        let p1 = try s1.commit()
        XCTAssertEqual(p1.url, "https://example.com/only")
        XCTAssertNil(p1.text)
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.itemsDirectoryURL(for: p1.id).path))
        let wire1 = try XCTUnwrap(p1.toActionJSONValue().objectValue)
        XCTAssertEqual(Set(wire1.keys), ["type", "id", "url", "items"])

        // 25 KiB of backslashes is < 32 KiB raw UTF-8, but ~50 KiB JSON-escaped -> staged as shared-text.txt.
        let slashes = String(repeating: "\\", count: 25 * 1024)
        let s2 = try store.beginStaging(nowMs: nowMs)
        try s2.appendText(slashes)
        let p2 = try s2.commit()
        XCTAssertNil(p2.text)
        XCTAssertEqual(p2.items.count, 1)
        XCTAssertEqual(p2.items[0].path, "shared-text.txt")
        XCTAssertEqual(p2.items[0].mime, "text/plain")
        XCTAssertEqual(p2.items[0].size, Int64(slashes.utf8.count))
        XCTAssertNoThrow(try p2.toActionJSONValue().validate(maxBytes: NativeIntakeLimits.maxActionPayloadBytes, rejectTier1Keys: true))
    }

    func testQuotaBoundsCancelAndDeinitCleanup() throws {
        XCTAssertEqual(ShareInboxQuota.standard.maxItems, 10)
        XCTAssertEqual(ShareInboxQuota.standard.maxItemBytes, 25 * 1024 * 1024)
        XCTAssertEqual(ShareInboxQuota.standard.maxTotalBytes, 50 * 1024 * 1024)

        let root = try makeTempDir("quota")
        let srcDir = try makeTempDir("qsrc")
        let quota = ShareInboxQuota(maxItems: 2, maxItemBytes: 100, maxTotalBytes: 150)
        let store = ShareInboxStore(rootURL: root, quota: quota)
        let nowMs: Int64 = 1_800_000_000_000

        let f80 = srcDir.appendingPathComponent("a.bin")
        let f101 = srcDir.appendingPathComponent("big.bin")
        let f50 = srcDir.appendingPathComponent("b.bin")
        let f10 = srcDir.appendingPathComponent("c.bin")
        try Data(repeating: 1, count: 80).write(to: f80)
        try Data(repeating: 2, count: 101).write(to: f101)
        try Data(repeating: 3, count: 50).write(to: f50)
        try Data(repeating: 4, count: 10).write(to: f10)

        let session = try store.beginStaging(nowMs: nowMs)
        _ = try session.stageFile(from: f80, suggestedName: nil, mimeType: nil)
        assertShareError(try session.stageFile(from: f101, suggestedName: nil, mimeType: nil), .itemTooLarge(maxBytes: 100))
        assertShareError(try session.stageFile(from: f80, suggestedName: "a2.bin", mimeType: nil), .totalTooLarge(maxBytes: 150))
        _ = try session.stageFile(from: f50, suggestedName: nil, mimeType: nil)
        assertShareError(try session.stageFile(from: f10, suggestedName: nil, mimeType: nil), .tooManyItems(max: 2))

        // Only the 2 valid files remain in staging.
        let staged = try FileManager.default.contentsOfDirectory(atPath: store.stagingDirectoryURL(for: session.id).path)
        XCTAssertEqual(Set(staged), ["a.bin", "b.bin"])

        // Cancel deletes staging directory cleanly.
        session.cancel()
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.stagingDirectoryURL(for: session.id).path))
        assertShareError(try session.commit(), .cancelled)

        // Empty commit deletes staging directory.
        let empty = try store.beginStaging(nowMs: nowMs)
        assertShareError(try empty.commit(), .emptyShare)
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.stagingDirectoryURL(for: empty.id).path))

        // Deinit deletes abandoned staging directory.
        var abandonedId = ""
        do {
            let abandoned = try store.beginStaging(nowMs: nowMs)
            abandonedId = abandoned.id
            _ = try abandoned.stageData(Data("hi".utf8), suggestedName: "hi.txt", mimeType: "text/plain")
            XCTAssertTrue(FileManager.default.fileExists(atPath: store.stagingDirectoryURL(for: abandonedId).path))
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.stagingDirectoryURL(for: abandonedId).path))
    }

    func testRejectsSymlinksDirectoriesAndTamperedManifests() throws {
        let root = try makeTempDir("sec")
        let outside = try makeTempDir("outside")
        let secret = outside.appendingPathComponent("secret.txt")
        try Data("top-secret".utf8).write(to: secret)
        let link = outside.appendingPathComponent("link.txt")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: secret)

        let store = ShareInboxStore(rootURL: root)
        let nowMs: Int64 = 1_800_000_000_000
        let session = try store.beginStaging(nowMs: nowMs)
        assertShareError(try session.stageFile(from: link, suggestedName: "link.txt", mimeType: "text/plain"), .symlinkRejected)
        assertShareError(try session.stageFile(from: outside, suggestedName: "dir", mimeType: nil), .notRegularFile)
        _ = try session.stageData(Data("ok".utf8), suggestedName: "ok.txt", mimeType: "text/plain")
        let payload = try session.commit()

        // Replace staged file with symlink -> rejected on load & read; clearShare preserves outside target.
        let stagedFile = store.itemsDirectoryURL(for: payload.id).appendingPathComponent("ok.txt")
        try FileManager.default.removeItem(at: stagedFile)
        try FileManager.default.createSymbolicLink(at: stagedFile, withDestinationURL: secret)
        assertShareError(try store.loadShare(id: payload.id, nowMs: nowMs), .symlinkRejected)
        assertShareError(try store.readShareItem(id: payload.id, path: "ok.txt", nowMs: nowMs), .symlinkRejected)
        XCTAssertTrue(try store.clearShare(id: payload.id))
        XCTAssertTrue(FileManager.default.fileExists(atPath: secret.path))

        // Tampered manifests fail closed.
        let id = UUID().uuidString.lowercased()
        let manifestURL = store.manifestURL(for: id)
        func writeManifest(_ p: SharePayload) throws {
            try JSONEncoder().encode(p).write(to: manifestURL)
        }
        try writeManifest(SharePayload(
            id: id,
            createdAtMs: nowMs,
            items: [SharedItem(mime: "text/plain", name: "a.txt", size: 1, path: "../secret.txt")]
        ))
        assertShareError(try store.loadShare(id: id, nowMs: nowMs), .invalidPath("../secret.txt"))

        try writeManifest(SharePayload(id: id, createdAtMs: nowMs, url: "javascript:alert(1)"))
        assertShareError(try store.loadShare(id: id, nowMs: nowMs), .invalidManifest("invalid url"))

        try writeManifest(SharePayload(v: 2, id: id, createdAtMs: nowMs, text: "hi"))
        assertShareError(try store.loadShare(id: id, nowMs: nowMs), .invalidManifest("unsupported version 2"))

        try writeManifest(SharePayload(id: UUID().uuidString.lowercased(), createdAtMs: nowMs, text: "hi"))
        assertShareError(try store.loadShare(id: id, nowMs: nowMs), .invalidManifest("id mismatch"))

        try writeManifest(SharePayload(id: id, createdAtMs: nowMs - NativeIntakeLimits.shareTTLMs - 1, text: "old"))
        assertShareError(try store.loadShare(id: id, nowMs: nowMs), .shareNotFound(id))

        try Data("{corrupt".utf8).write(to: manifestURL)
        assertShareError(try store.loadShare(id: id, nowMs: nowMs), .invalidManifest("malformed JSON"))

        // Symlinked manifest rejected.
        try FileManager.default.removeItem(at: manifestURL)
        try FileManager.default.createSymbolicLink(at: manifestURL, withDestinationURL: secret)
        assertShareError(try store.loadShare(id: id, nowMs: nowMs), .symlinkRejected)
    }

    func testSweepExpiredRemovesStaleAndCorruptEntriesOnly() throws {
        let root = try makeTempDir("sweep")
        let store = ShareInboxStore(rootURL: root)
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let nowMs = Int64(now.timeIntervalSince1970 * 1_000)
        let oldDate = now.addingTimeInterval(-(NativeIntakeLimits.shareTTLSeconds + 60))
        let oldMs = Int64(oldDate.timeIntervalSince1970 * 1_000)
        let fm = FileManager.default

        // Fresh share (kept)
        let freshSession = try store.beginStaging(nowMs: nowMs - 1_000)
        _ = try freshSession.stageData(Data("fresh".utf8), suggestedName: "f.txt", mimeType: "text/plain")
        let fresh = try freshSession.commit()

        // Newer fresh share (kept, ordered after `fresh`)
        let fresh2Session = try store.beginStaging(nowMs: nowMs - 500)
        try fresh2Session.appendText("second")
        let fresh2 = try fresh2Session.commit()

        // Expired by createdAtMs (removed along with its items dir)
        let expiredSession = try store.beginStaging(nowMs: oldMs)
        _ = try expiredSession.stageData(Data("old".utf8), suggestedName: "o.txt", mimeType: "text/plain")
        let expired = try expiredSession.commit()

        // Corrupt manifest + matching dir (removed)
        let corruptId = UUID().uuidString.lowercased()
        try Data("not-json".utf8).write(to: store.manifestURL(for: corruptId))
        try fm.createDirectory(at: store.itemsDirectoryURL(for: corruptId), withIntermediateDirectories: true)

        // Old orphan dir and old .tmp dir (removed)
        let orphanDir = store.itemsDirectoryURL(for: UUID().uuidString.lowercased())
        try fm.createDirectory(at: orphanDir, withIntermediateDirectories: true)
        try fm.setAttributes([.modificationDate: oldDate], ofItemAtPath: orphanDir.path)
        let oldTmp = root.appendingPathComponent(".tmp-\(UUID().uuidString.lowercased())", isDirectory: true)
        try fm.createDirectory(at: oldTmp, withIntermediateDirectories: true)
        try fm.setAttributes([.modificationDate: oldDate], ofItemAtPath: oldTmp.path)

        // Fresh in-flight .tmp dir (kept)
        let freshTmp = root.appendingPathComponent(".tmp-\(UUID().uuidString.lowercased())", isDirectory: true)
        try fm.createDirectory(at: freshTmp, withIntermediateDirectories: true)
        try fm.setAttributes([.modificationDate: now], ofItemAtPath: freshTmp.path)

        // Ensure fresh manifests have mtime >= cutoff regardless of host clock.
        try fm.setAttributes([.modificationDate: now], ofItemAtPath: store.manifestURL(for: fresh.id).path)
        try fm.setAttributes([.modificationDate: now], ofItemAtPath: store.manifestURL(for: fresh2.id).path)
        try fm.setAttributes([.modificationDate: now], ofItemAtPath: store.manifestURL(for: expired.id).path)

        let removed = store.sweepExpired(now: now)
        XCTAssertEqual(removed, 6)
        XCTAssertEqual(store.listPendingShareIds(nowMs: nowMs), [fresh.id, fresh2.id])
        XCTAssertFalse(fm.fileExists(atPath: store.manifestURL(for: expired.id).path))
        XCTAssertFalse(fm.fileExists(atPath: store.itemsDirectoryURL(for: expired.id).path))
        XCTAssertFalse(fm.fileExists(atPath: store.manifestURL(for: corruptId).path))
        XCTAssertFalse(fm.fileExists(atPath: store.itemsDirectoryURL(for: corruptId).path))
        XCTAssertFalse(fm.fileExists(atPath: orphanDir.path))
        XCTAssertFalse(fm.fileExists(atPath: oldTmp.path))
        XCTAssertTrue(fm.fileExists(atPath: freshTmp.path))
    }

    // MARK: - NativeActionQueue

    func testQueueColdStartHandoffDedupAndSurfaceAuthorization() {
        var queue = NativeActionQueue(maxPending: 4)
        let shareId = UUID().uuidString.lowercased()
        let share = SharePayload(id: shareId, createdAtMs: 1_000, url: "https://example.com")

        let seq1 = queue.enqueue(.shortcut(.record))
        let seq2 = queue.enqueue(.share(share))
        XCTAssertNotNil(seq1)
        XCTAssertNotNil(seq2)
        // Duplicate share ID (even uppercase) is dropped.
        XCTAssertNil(queue.enqueue(.share(SharePayload(id: shareId.uppercased(), createdAtMs: 1_000, text: "dup"))))

        let zoneA1 = NativeIntakeSurfaceToken(surface: .zoneA, generation: 1)
        let zoneBAlpha = NativeIntakeSurfaceToken(surface: .normalizedZoneB("ALPHA"), generation: 1)
        let zoneBBeta = NativeIntakeSurfaceToken(surface: .normalizedZoneB("beta"), generation: 1)

        // First flush to Zone A delivers both; second flush while in-flight or delivered is empty.
        let batch1 = queue.beginDispatch(to: zoneA1)
        XCTAssertEqual(batch1.map(\.seq), [seq1!, seq2!])
        XCTAssertTrue(queue.beginDispatch(to: zoneA1).isEmpty)
        queue.completeDispatch(seq: seq1!, to: zoneA1, outcome: .delivered(consumed: false))
        queue.completeDispatch(seq: seq2!, to: zoneA1, outcome: .delivered(consumed: false))
        XCTAssertTrue(queue.beginDispatch(to: zoneA1).isEmpty)

        // Zone A -> Zone B handoff: seq1 consumed in Zone A, seq2 still unconsumed.
        XCTAssertEqual(queue.zoneAHandoffCandidates().map(\.seq), [seq1!, seq2!])
        queue.resolveZoneAHandoff(reclaimedSeqs: [seq2!], consumedSeqs: [seq1!])

        // Failed dispatch to Zone B alpha rolls back AND revokes share authorization.
        let alphaAttempt1 = queue.beginDispatch(to: zoneBAlpha)
        XCTAssertEqual(alphaAttempt1.map(\.seq), [seq2!])
        XCTAssertTrue(queue.isShareAuthorized(id: shareId, for: zoneBAlpha.surface))
        XCTAssertFalse(queue.isShareAuthorized(id: shareId, for: zoneBBeta.surface))
        XCTAssertFalse(queue.isShareAuthorized(id: shareId, for: .demo))
        queue.completeDispatch(seq: seq2!, to: zoneBAlpha, outcome: .failed)
        XCTAssertFalse(queue.isShareAuthorized(id: shareId, for: zoneBAlpha.surface))

        // Successful dispatch to Zone B alpha removes it from queue (never delivered to beta).
        let alphaAttempt2 = queue.beginDispatch(to: zoneBAlpha)
        XCTAssertEqual(alphaAttempt2.map(\.seq), [seq2!])
        queue.completeDispatch(seq: seq2!, to: zoneBAlpha, outcome: .delivered(consumed: false))
        XCTAssertEqual(queue.count, 0)
        XCTAssertTrue(queue.beginDispatch(to: zoneBBeta).isEmpty)
        XCTAssertTrue(queue.isShareAuthorized(id: shareId, for: zoneBAlpha.surface))
        XCTAssertTrue(queue.isShareAuthorized(id: shareId, for: .zoneA))
        XCTAssertFalse(queue.isShareAuthorized(id: shareId, for: zoneBBeta.surface))

        // clearShare / revokeSurface revoke authorization.
        queue.markShareCleared(id: shareId)
        XCTAssertFalse(queue.isShareAuthorized(id: shareId, for: zoneBAlpha.surface))

        // Zone A drainPending acks already-delivered same-gen item without duplicating, returns new item.
        let s3 = queue.enqueue(.shortcut(.capture))!
        _ = queue.beginDispatch(to: zoneA1)
        queue.completeDispatch(seq: s3, to: zoneA1, outcome: .delivered(consumed: false))
        let s4 = queue.enqueue(.shortcut(.search))!
        let drained = queue.drainPending(for: zoneA1)
        XCTAssertEqual(drained.map(\.seq), [s4])
        XCTAssertEqual(queue.count, 0)

        // Zone A reload re-queues unconsumed deliveredToZoneA item once.
        let s5 = queue.enqueue(.shortcut(.record))!
        _ = queue.beginDispatch(to: zoneA1)
        queue.completeDispatch(seq: s5, to: zoneA1, outcome: .delivered(consumed: false))
        queue.markZoneAReset()
        let zoneA2 = NativeIntakeSurfaceToken(surface: .zoneA, generation: 2)
        XCTAssertEqual(queue.beginDispatch(to: zoneA2).map(\.seq), [s5])
        queue.completeDispatch(seq: s5, to: zoneA2, outcome: .delivered(consumed: true))
        XCTAssertEqual(queue.count, 0)
    }

    // MARK: - Bridge Envelope, Gate & JavaScriptCore Scripts

    func testNativeIntakeGateAndRequestDecoding() throws {
        let shareId = UUID().uuidString.lowercased()
        let zoneAFrame = FrameContext(
            isMainFrame: true,
            securityOrigin: WebOrigin(scheme: "capacitor", host: "localhost", port: nil),
            frameURL: URL(string: "capacitor://localhost/index.html"),
            webViewURL: URL(string: "capacitor://localhost/index.html")
        )
        let paired = try NormalizedServerURL.parse("https://imp.example.com/app", requireExplicitScheme: true)
        let zoneBFrame = FrameContext(
            isMainFrame: true,
            securityOrigin: WebOrigin(scheme: "https", host: "imp.example.com", port: nil),
            frameURL: URL(string: "https://imp.example.com/app/shell.html"),
            webViewURL: URL(string: "https://imp.example.com/app/shell.html")
        )
        let widgetFrame = FrameContext(
            isMainFrame: true,
            securityOrigin: WebOrigin(scheme: "https", host: "imp.example.com", port: nil),
            frameURL: URL(string: "https://imp.example.com/app/widget_frame"),
            webViewURL: URL(string: "https://imp.example.com/app/widget_frame")
        )
        let subFrame = FrameContext(
            isMainFrame: false,
            securityOrigin: zoneAFrame.securityOrigin,
            frameURL: zoneAFrame.frameURL,
            webViewURL: zoneAFrame.webViewURL
        )

        var gate = NativeIntakeGate(ratePerSecond: 10, burst: 6)
        XCTAssertEqual(
            try gate.authorizeZoneA(frame: zoneAFrame, body: ["v": 1, "id": "1", "op": "ready", "args": [:]], now: 1),
            .ready
        )
        XCTAssertEqual(
            try gate.authorizeZoneB(frame: zoneBFrame, pairedServer: paired, body: ["v": 1, "id": "2", "op": "drainPending", "args": [:]], now: 1),
            .drainPending
        )
        let readReq = try gate.authorizeZoneB(
            frame: zoneBFrame,
            pairedServer: paired,
            body: ["v": 1, "id": "3", "op": "readShareItem", "args": ["id": shareId, "path": "photo.jpg", "offset": NSNull()]],
            now: 1
        )
        XCTAssertEqual(
            readReq,
            .readShareItem(id: shareId, path: "photo.jpg", offset: 0, length: NativeIntakeLimits.defaultReadChunkBytes)
        )
        XCTAssertEqual(readReq.maxReplyBytes, NativeIntakeLimits.maxReadReplyBytes)
        XCTAssertEqual(
            try gate.authorizeZoneA(frame: zoneAFrame, body: ["v": 1, "id": "4", "op": "clearShare", "args": ["id": shareId]], now: 1),
            .clearShare(id: shareId)
        )
        XCTAssertEqual(
            try gate.authorizeZoneA(frame: zoneAFrame, body: ["v": 1, "id": "5", "op": "checkMicrophonePermission", "args": [:]], now: 1),
            .checkMicrophonePermission
        )

        // Subframe & sandboxed frame rejected before consuming tokens.
        XCTAssertThrowsError(try gate.authorizeZoneA(frame: subFrame, body: ["v": 1, "id": "x", "op": "ready", "args": [:]], now: 1))
        XCTAssertThrowsError(try gate.authorizeZoneB(frame: widgetFrame, pairedServer: paired, body: ["v": 1, "id": "x", "op": "ready", "args": [:]], now: 1))

        // 6th consumes last burst token; 7th is rate-limited.
        XCTAssertThrowsError(
            try gate.authorizeZoneA(
                frame: zoneAFrame,
                body: ["v": 1, "id": "6", "op": "readShareItem", "args": ["id": shareId, "path": "../evil"]],
                now: 1
            )
        )
        XCTAssertThrowsError(
            try gate.authorizeZoneA(frame: zoneAFrame, body: ["v": 1, "id": "7", "op": "ready", "args": [:]], now: 1)
        ) { err in
            XCTAssertEqual(err as? BridgeError, .rateLimited)
        }

        // Unknown op, extra arg, and oversized length rejected.
        var freshGate = NativeIntakeGate()
        XCTAssertThrowsError(try freshGate.authorizeZoneA(frame: zoneAFrame, body: ["v": 1, "id": "1", "op": "nope", "args": [:]], now: 1))
        XCTAssertThrowsError(try freshGate.authorizeZoneA(frame: zoneAFrame, body: ["v": 1, "id": "2", "op": "ready", "args": ["extra": 1]], now: 1))
        XCTAssertThrowsError(try freshGate.authorizeZoneA(
            frame: zoneAFrame,
            body: ["v": 1, "id": "3", "op": "readShareItem", "args": ["id": shareId, "path": "a.txt", "length": NativeIntakeLimits.maxReadChunkBytes + 1]],
            now: 1
        ))
        XCTAssertThrowsError(try freshGate.authorizeZoneA(
            frame: zoneAFrame,
            body: ["v": 1, "id": "4", "op": "ready", "args": ["access_token": "leak"]],
            now: 1
        ))
    }

    #if canImport(JavaScriptCore)
    func testBootstrapDispatchAndReclaimScriptsInJavaScriptCore() throws {
        func makeContext(origin: String, proto: String, host: String, pathname: String, isTop: Bool = true) throws -> JSContext {
            let ctx = try XCTUnwrap(JSContext())
            var exceptions: [String] = []
            ctx.exceptionHandler = { _, exc in
                exceptions.append(exc?.toString() ?? "unknown JS error")
            }
            ctx.evaluateScript("""
            function CustomEvent(type, init) { this.type = type; this.detail = init ? init.detail : undefined; }
            var events = [];
            var posted = [];
            var window = {
              location: { origin: \(try JSONValue.string(origin).encodeString()), protocol: \(try JSONValue.string(proto).encodeString()), host: \(try JSONValue.string(host).encodeString()), pathname: \(try JSONValue.string(pathname).encodeString()) },
              dispatchEvent: function(ev) { events.push(ev); return true; },
              webkit: { messageHandlers: { ImpNativeIntake: { postMessage: function(env) { posted.push(env); return Promise.resolve({ ok: true, actions: [] }); } } } }
            };
            window.top = \(isTop ? "window" : "{}");
            """)
            XCTAssertTrue(exceptions.isEmpty, "setup error: \(exceptions)")
            return ctx
        }

        // Zone A works with both "capacitor://localhost" and WHATWG "null" origin.
        for origin in ["capacitor://localhost", "null"] {
            let ctx = try makeContext(origin: origin, proto: "capacitor:", host: "localhost", pathname: "/index.html")
            var jsErr: String?
            ctx.exceptionHandler = { _, exc in jsErr = exc?.toString() }
            ctx.evaluateScript(NativeIntakeScripts.makeZoneABootstrapScript())
            XCTAssertNil(jsErr)
            XCTAssertEqual(ctx.evaluateScript("Object.isFrozen(window.ImpNativeIntake)")?.toBool(), true)
            XCTAssertEqual(ctx.evaluateScript("Array.isArray(window.__impPendingNativeActions)")?.toBool(), true)
            XCTAssertEqual(
                ctx.evaluateScript("Object.keys(window.ImpNativeIntake).sort().join(',')")?.toString(),
                "checkMicrophonePermission,clearShare,drainPending,readShareItem,ready"
            )
        }

        // Zone B rejects opaque "null" origin, wrong origin, subframe, and /imp-frame.html.
        let paired = try NormalizedServerURL.parse("https://imp.example.com/app", requireExplicitScheme: true)
        let zbScript = NativeIntakeScripts.makeBootstrapScript(for: paired)
        for (origin, path, isTop) in [
            ("null", "/app/shell.html", true),
            ("https://evil.example", "/app/shell.html", true),
            ("https://imp.example.com", "/app/shell.html", false),
            ("https://imp.example.com", "/app/imp-frame.html", true),
            ("https://imp.example.com", "/other/shell.html", true),
        ] {
            let ctx = try makeContext(origin: origin, proto: "https:", host: "imp.example.com", pathname: path, isTop: isTop)
            ctx.evaluateScript(zbScript)
            XCTAssertEqual(ctx.evaluateScript("typeof window.ImpNativeIntake")?.toString(), "undefined")
        }

        // Dispatch + reclaim flow.
        let ctx = try makeContext(origin: "capacitor://localhost", proto: "capacitor:", host: "localhost", pathname: "/index.html")
        var jsErr: String?
        ctx.exceptionHandler = { _, exc in jsErr = exc?.toString() }
        ctx.evaluateScript(NativeIntakeScripts.makeZoneABootstrapScript())
        ctx.evaluateScript("var dispatch = function(payload, seq, trackKey) { \(NativeIntakeScripts.dispatchActionScript) };")
        ctx.evaluateScript("var reclaim = function(seqs, trackKey) { \(NativeIntakeScripts.reclaimZoneAActionsScript) };")
        XCTAssertNil(jsErr)

        // 1) Unconsumed dispatch stays in __impPendingNativeActions and emits CustomEvent.
        XCTAssertEqual(ctx.evaluateScript("dispatch({ type: 'shortcut', action: 'record' }, '1', 'tk')")?.toBool(), false)
        XCTAssertEqual(ctx.evaluateScript("dispatch({ type: 'shortcut', action: 'capture' }, '2', 'tk')")?.toBool(), false)
        XCTAssertEqual(ctx.evaluateScript("window.__impPendingNativeActions.length")?.toInt32(), 2)
        XCTAssertEqual(ctx.evaluateScript("events.length")?.toInt32(), 2)
        XCTAssertEqual(ctx.evaluateScript("events[0].type")?.toString(), "imp:native-action")

        // 2) Handler returning true marks consumed and splices from __impPendingNativeActions.
        ctx.evaluateScript("window.__impDispatchNativeAction = function(p) { return p.action === 'search'; };")
        XCTAssertEqual(ctx.evaluateScript("dispatch({ type: 'shortcut', action: 'search' }, '3', 'tk')")?.toBool(), true)
        XCTAssertEqual(ctx.evaluateScript("window.__impPendingNativeActions.length")?.toInt32(), 2)

        // 3) Consumer shifts item '1'; reclaim returns only '2' and clears it from Zone A.
        ctx.evaluateScript("window.__impPendingNativeActions.shift();")
        XCTAssertEqual(ctx.evaluateScript("JSON.stringify(reclaim(['1', '2'], 'tk'))")?.toString(), #"["2"]"#)
        XCTAssertEqual(ctx.evaluateScript("window.__impPendingNativeActions.length")?.toInt32(), 0)
        XCTAssertNil(jsErr)
    }
    #endif

    func testSlotReadinessStateBlocksUnrevealedFailedAndStaleGenerations() {
        var state = NativeIntakeSlotState()
        XCTAssertFalse(state.isReady)
        XCTAssertFalse(state.markReady(forGeneration: state.generation))

        // Cached-shell boot cannot be armed by early page ready()/drainPending() before .revealReady.
        state.beginCachedShellBoot()
        let cachedGen = state.generation
        XCTAssertFalse(state.isReady)
        XCTAssertFalse(state.markReady(forGeneration: cachedGen))
        XCTAssertFalse(state.isReady)

        // .fallbackAndClearShell invalidates, bumps generation, and blocks late ready() even for the new generation.
        state.invalidate()
        let failedGen = state.generation
        XCTAssertGreaterThan(failedGen, cachedGen)
        XCTAssertFalse(state.markReady(forGeneration: cachedGen))
        XCTAssertFalse(state.markReady(forGeneration: failedGen))
        XCTAssertFalse(state.isReady)

        // A second cached-shell boot becomes ready only on .revealReady.
        state.beginCachedShellBoot()
        let retryGen = state.generation
        XCTAssertFalse(state.markReady(forGeneration: retryGen))
        state.markCachedShellRevealed()
        XCTAssertTrue(state.isReady)
        XCTAssertTrue(state.markReady(forGeneration: retryGen))

        // Online load rejects stale generation completions across awaits and re-arms after terminate + reload.
        state.beginOnlineLoad()
        let onlineGen1 = state.generation
        XCTAssertFalse(state.isReady)
        XCTAssertFalse(state.markReady(forGeneration: retryGen))
        state.beginOnlineLoad()
        let onlineGen2 = state.generation
        XCTAssertFalse(state.markReady(forGeneration: onlineGen1))
        XCTAssertTrue(state.markReady(forGeneration: onlineGen2))
        XCTAssertTrue(state.isReady)

        state.invalidate()
        XCTAssertFalse(state.isReady)
        XCTAssertFalse(state.markReady(forGeneration: onlineGen2))
        state.beginOnlineLoad()
        XCTAssertTrue(state.markReady(forGeneration: state.generation))
    }

    func testSweepExpiredPreservesFreshLockedManifestAndItems() throws {
        #if canImport(Darwin)
        try XCTSkipIf(geteuid() == 0, "chmod 000 does not trigger EACCES as root")
        let root = try makeTempDir("bfu-sweep")
        let store = ShareInboxStore(rootURL: root)
        let session = try store.beginStaging()
        _ = try session.stageData(Data("voice".utf8), suggestedName: "memo.m4a", mimeType: "audio/mp4")
        let payload = try session.commit()

        let manifestURL = root.appendingPathComponent("share-\(payload.id).json")
        let itemsURL = root.appendingPathComponent(payload.id, isDirectory: true)
        XCTAssertEqual(chmod(manifestURL.path, 0o000), 0)
        defer { _ = chmod(manifestURL.path, 0o600) }

        // Confirm open fails with .lockedBeforeFirstUnlock (EACCES).
        assertShareError(try store.loadShare(id: payload.id), .lockedBeforeFirstUnlock)

        // Fresh locked manifest and its staged items directory must survive sweepExpired.
        XCTAssertEqual(store.sweepExpired(), 0)
        XCTAssertTrue(FileManager.default.fileExists(atPath: manifestURL.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: itemsURL.path))

        // Once unlocked, the share loads cleanly.
        XCTAssertEqual(chmod(manifestURL.path, 0o600), 0)
        XCTAssertEqual(try store.loadShare(id: payload.id).id, payload.id)
        #endif
    }

    func testURLPercentEncodingCapLinearParenTrimAndWhitespaceAppend() throws {
        // 2,000 × "é" = 4,000 UTF-8 bytes (<= 8,192), but percent-encodes to 12,000 bytes (> 8,192).
        let expanding = "https://example.com/" + String(repeating: "é", count: 2_000)
        XCTAssertLessThan(expanding.utf8.count, NativeIntakeLimits.maxURLBytes)
        XCTAssertNil(ShareSanitizer.validateShareURL(expanding))
        XCTAssertNil(ShareSanitizer.extractURL(from: expanding))
        XCTAssertNil(ShareSanitizer.extractURL(from: "see \(expanding) now"))

        let root = try makeTempDir("url-cap")
        let store = ShareInboxStore(rootURL: root)
        let session = try store.beginStaging()
        XCTAssertFalse(session.setURLIfAbsent(expanding))
        XCTAssertFalse(try session.appendText("   \n\t  "))
        XCTAssertTrue(try session.appendText("hello"))
        XCTAssertTrue(session.setURLIfAbsent("https://example.com/ok"))
        let committed = try session.commit()
        XCTAssertEqual(committed.url, "https://example.com/ok")
        XCTAssertEqual(committed.text, "hello")

        // Tampered manifest with a percent-encoding-expanding URL is rejected on loadShare.
        let tamperedId = UUID().uuidString.lowercased()
        let tampered = SharePayload(
            v: NativeIntakeLimits.manifestVersion,
            id: tamperedId,
            createdAtMs: Int64(Date().timeIntervalSince1970 * 1_000),
            url: expanding,
            items: []
        )
        let tamperedURL = root.appendingPathComponent("share-\(tamperedId).json")
        try JSONEncoder().encode(tampered).write(to: tamperedURL)
        assertShareError(try store.loadShare(id: tamperedId), .invalidManifest("invalid url"))

        // O(N) trailing-paren trimming on 32,000 trailing ')' plus balanced-paren preservation.
        let manyParens = "https://a.com/" + String(repeating: ")", count: 32_000)
        let start = ProcessInfo.processInfo.systemUptime
        let extracted = ShareSanitizer.extractURL(from: manyParens)
        let elapsed = ProcessInfo.processInfo.systemUptime - start
        XCTAssertEqual(extracted?.url, "https://a.com/")
        XCTAssertLessThan(elapsed, 2.0)
        XCTAssertEqual(
            ShareSanitizer.extractURL(from: "read https://en.wikipedia.org/wiki/Foo_(bar)).")?.url,
            "https://en.wikipedia.org/wiki/Foo_(bar)"
        )
    }

    func testQueueIdempotentClearedShareTrackingIsBoundedAndRevocable() {
        var queue = NativeActionQueue(maxPending: 8, maxSeenShares: 2)
        let zoneB = NativeIntakeSurface.normalizedZoneB("11111111-1111-4111-8111-111111111111")
        let sibling = NativeIntakeSurface.normalizedZoneB("22222222-2222-4222-8222-222222222222")
        let token = NativeIntakeSurfaceToken(surface: zoneB, generation: 1)

        func makeShare(_ id: String) -> SharePayload {
            SharePayload(
                v: NativeIntakeLimits.manifestVersion,
                id: id,
                createdAtMs: 1_000,
                text: "note",
                items: []
            )
        }

        let ids = (0..<3).map { _ in UUID().uuidString.lowercased() }
        for id in ids {
            XCTAssertNotNil(queue.enqueue(.share(makeShare(id))))
            _ = queue.drainPending(for: token)
            XCTAssertTrue(queue.isShareAuthorized(id: id, for: zoneB))
            XCTAssertFalse(queue.wasShareCleared(id: id, for: zoneB))
            queue.markShareCleared(id: id)
            XCTAssertFalse(queue.isShareAuthorized(id: id, for: zoneB))
            XCTAssertTrue(queue.wasShareCleared(id: id, for: zoneB))
            XCTAssertFalse(queue.wasShareCleared(id: id, for: sibling))
        }

        // Bounded by maxSeenShares (2): oldest evicted, newest two retained.
        XCTAssertFalse(queue.wasShareCleared(id: ids[0], for: zoneB))
        XCTAssertTrue(queue.wasShareCleared(id: ids[1], for: zoneB))
        XCTAssertTrue(queue.wasShareCleared(id: ids[2], for: zoneB))

        // Revoking the surface drops both authorized and cleared tracking.
        queue.revokeSurface(zoneB)
        XCTAssertFalse(queue.wasShareCleared(id: ids[1], for: zoneB))
        XCTAssertFalse(queue.wasShareCleared(id: ids[2], for: zoneB))
    }

    #if canImport(Darwin)
    func testShareExtensionActivationRulePredicateEvaluates() {
        let rule = #"SUBQUERY(extensionItems, $extensionItem, SUBQUERY($extensionItem.attachments, $attachment, ANY $attachment.registeredTypeIdentifiers UTI-CONFORMS-TO "public.url" OR ANY $attachment.registeredTypeIdentifiers UTI-CONFORMS-TO "public.text" OR ANY $attachment.registeredTypeIdentifiers UTI-CONFORMS-TO "public.image" OR ANY $attachment.registeredTypeIdentifiers UTI-CONFORMS-TO "public.audio" OR ANY $attachment.registeredTypeIdentifiers UTI-CONFORMS-TO "com.adobe.pdf" OR ANY $attachment.registeredTypeIdentifiers UTI-CONFORMS-TO "public.file-url" OR ANY $attachment.registeredTypeIdentifiers UTI-CONFORMS-TO "public.data").@count >= 1).@count >= 1 AND SUBQUERY(extensionItems, $extensionItem, $extensionItem.attachments.@count > 10).@count == 0 AND extensionItems.@count <= 10"#
        let predicate = NSPredicate(format: rule)
        XCTAssertFalse(predicate.predicateFormat.isEmpty)

        for uti in [
            "public.url",
            "public.plain-text",
            "public.png",
            "public.mpeg-4-audio",
            "com.adobe.pdf",
            "public.file-url",
            "public.json",
        ] {
            let input: [String: Any] = ["extensionItems": [["attachments": [["registeredTypeIdentifiers": [uti]]]]]]
            XCTAssertTrue(predicate.evaluate(with: input), "expected activation rule to accept \(uti)")
        }
        let ten = Array(repeating: ["registeredTypeIdentifiers": ["public.png"]], count: 10)
        XCTAssertTrue(predicate.evaluate(with: ["extensionItems": [["attachments": ten]]]))
        let eleven = Array(repeating: ["registeredTypeIdentifiers": ["public.png"]], count: 11)
        XCTAssertFalse(predicate.evaluate(with: ["extensionItems": [["attachments": eleven]]]))
        let elevenItems = Array(repeating: ["attachments": [["registeredTypeIdentifiers": ["public.url"]]]], count: 11)
        XCTAssertFalse(predicate.evaluate(with: ["extensionItems": elevenItems]))
        XCTAssertFalse(predicate.evaluate(with: ["extensionItems": [["attachments": []]]]))
        XCTAssertFalse(predicate.evaluate(with: ["extensionItems": [["attachments": [["registeredTypeIdentifiers": ["public.folder"]]]]]]))

        // Verify the rule matches Share/Info.plist when running inside the source checkout (SwiftPM).
        let plistURL = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Share/Info.plist")
        if let data = try? Data(contentsOf: plistURL),
           let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
           let ext = plist["NSExtension"] as? [String: Any],
           let attrs = ext["NSExtensionAttributes"] as? [String: Any] {
            XCTAssertEqual(attrs["NSExtensionActivationRule"] as? String, rule)
        }
    }
    #endif
}
