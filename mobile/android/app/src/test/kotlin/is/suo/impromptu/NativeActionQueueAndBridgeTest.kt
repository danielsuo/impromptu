package `is`.suo.impromptu

import java.io.ByteArrayInputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class NativeActionQueueAndBridgeTest {
  @get:Rule val temp = TemporaryFolder()

  private val sampleId = "11111111-2222-4333-8444-555555555555"

  @Test
  fun coldStartQueuesAndDeliversExactlyOnceAcrossReadyAndRecreation() {
    val queue = NativeActionQueue()
    val shortcut = NativeAction.Shortcut(ShortcutAction.RECORD)
    val share = NativeAction.Share(sampleId, "hi", null, null, emptyList())

    assertNull(queue.enqueue(shortcut).deliverNow)
    assertNull(queue.enqueue(share).deliverNow)
    // Duplicate share ID while queued is ignored.
    assertNull(queue.enqueue(share).deliverNow)
    assertEquals(2, queue.pendingCount())

    // Snapshot saved before delivery restores cleanly into a fresh process without duplicates.
    val snapshot = queue.snapshotUndeliveredJson()
    assertEquals(2, snapshot.size)
    queue.restoreUndeliveredJson(snapshot)
    assertEquals(2, queue.pendingCount())

    val freshProcessQueue = NativeActionQueue()
    freshProcessQueue.restoreUndeliveredJson(snapshot)
    assertEquals(listOf(shortcut, share), freshProcessQueue.markReadyAndDrain())
    assertTrue(freshProcessQueue.snapshotUndeliveredJson().isEmpty())

    // Escaped inline text exceeding 64 KiB JSON still round-trips within MAX_SNAPSHOT_BYTES.
    val escapedQueue = NativeActionQueue()
    val quoteShare =
      NativeAction.Share(
        "22222222-2222-4333-8444-555555555555",
        "\"".repeat(NativeIntakeConstants.MAX_INLINE_TEXT_BYTES),
        null,
        null,
        emptyList(),
      )
    escapedQueue.enqueue(quoteShare)
    val escapedSnap = escapedQueue.snapshotUndeliveredJson()
    assertEquals(1, escapedSnap.size)
    assertTrue(escapedSnap[0].length > NativeIntakeConstants.MAX_ENVELOPE_BYTES)
    val restoredEscaped = NativeActionQueue()
    restoredEscaped.restoreUndeliveredJson(escapedSnap)
    assertEquals(listOf(quoteShare), restoredEscaped.markReadyAndDrain())

    // First ready drains once; subsequent ready/onPageFinished and stale snapshot do not replay.
    assertEquals(listOf(shortcut, share), queue.markReadyAndDrain())
    assertTrue(queue.markReadyAndDrain().isEmpty())
    queue.restoreUndeliveredJson(snapshot)
    assertEquals(0, queue.pendingCount())

    // Warm resume while ready delivers immediately; navigation start re-buffers.
    val search = NativeAction.Shortcut(ShortcutAction.SEARCH)
    assertEquals(search, queue.enqueue(search).deliverNow)
    queue.markNotReady()
    val capture = NativeAction.Shortcut(ShortcutAction.CAPTURE)
    assertNull(queue.enqueue(capture).deliverNow)
    assertEquals(listOf(capture), queue.markReadyAndDrain())
  }

  @Test
  fun queueEvictsOldestShareIdsWhenFullAndRequeuesOnDetach() {
    val queue = NativeActionQueue(maxPending = 2)
    val id1 = "00000000-0000-4000-8000-000000000001"
    val id2 = "00000000-0000-4000-8000-000000000002"
    val id3 = "00000000-0000-4000-8000-000000000003"
    queue.enqueue(NativeAction.Share(id1, "1", null, null, emptyList()))
    queue.enqueue(NativeAction.Share(id2, "2", null, null, emptyList()))
    val out = queue.enqueue(NativeAction.Share(id3, "3", null, null, emptyList()))
    assertEquals(listOf(id1), out.evictedShareIds)

    val drained = queue.markReadyAndDrain()
    assertEquals(listOf(id2, id3), drained.map { (it as NativeAction.Share).id })
    queue.requeueUndelivered(drained)
    assertFalse(queue.isReady())
    assertEquals(drained, queue.markReadyAndDrain())
  }

  @Test
  fun dispatchScriptAndBootstrapExposeCanonicalContract() {
    val script =
      NativeActionQueue.buildDispatchScript(
        NativeAction.Share(sampleId, "</script>\u2028", "https://example.com", "T", emptyList())
      )
    assertTrue(script.contains("window.__impPendingNativeActions"))
    assertTrue(script.contains("window.__impDispatchNativeAction"))
    assertTrue(script.contains("CustomEvent('imp:native-action'"))
    assertFalse(script.contains("</script>"))
    assertFalse(script.contains("\u2028"))

    val shortcutJson = StrictJson.encode(NativeAction.Shortcut(ShortcutAction.RECORD).toJson())
    assertEquals("""{"type":"shortcut","action":"record"}""", shortcutJson)

    val boot = NativeActionQueue.BOOTSTRAP_SCRIPT
    for (token in listOf(
      "window.top !== window",
      "Object.freeze",
      "ImpNativeIntake",
      "ready:",
      "drainPending:",
      "readShareItem:",
      "clearShare:",
      "checkMicrophonePermission:",
      "requestMicrophonePermission:",
    )) {
      assertTrue("bootstrap missing $token", boot.contains(token))
    }
  }

  @Test
  fun frameGuardZoneAAssetPathAndMicPolicyFailClosed() {
    val origin = NativeIntakeConstants.ZONE_A_ORIGIN
    val entry = NativeIntakeConstants.ZONE_A_ENTRY_URL
    assertTrue(FrameGuard.isAuthorized(true, origin, entry))
    assertTrue(FrameGuard.isAuthorized(true, "$origin/", "$origin/index.html?view=chat"))
    assertFalse(FrameGuard.isAuthorized(false, origin, entry))
    assertFalse(FrameGuard.isAuthorized(true, "http://appassets.androidplatform.net", entry))
    assertFalse(FrameGuard.isAuthorized(true, "https://localhost", entry))
    assertFalse(FrameGuard.isAuthorized(true, "https://appassets.androidplatform.net:8443", entry))
    assertFalse(FrameGuard.isAuthorized(true, "https://u@appassets.androidplatform.net", entry))
    assertFalse(FrameGuard.isAuthorized(true, origin, "$origin/api/frame/cap123"))
    assertFalse(FrameGuard.isAuthorized(true, origin, "$origin/widget_frame"))
    assertFalse(FrameGuard.isAuthorized(true, origin, "$origin/a/../index.html"))

    assertEquals("www/index.html", ZoneAAssetPath.resolve(""))
    assertEquals("www/index.html", ZoneAAssetPath.resolve("/"))
    assertEquals("www/zone-a/main.js", ZoneAAssetPath.resolve("/zone-a/main.js"))
    assertNull(ZoneAAssetPath.resolve("../secret"))
    assertNull(ZoneAAssetPath.resolve("a//b.js"))
    assertNull(ZoneAAssetPath.resolve("a\\b.js"))
    assertNull(ZoneAAssetPath.resolve("dir/"))
    assertEquals("text/javascript", ZoneAAssetPath.mimeTypeFor("www/zone-a/main.js"))
    assertEquals("text/javascript", ZoneAAssetPath.mimeTypeFor("www/mod.mjs"))

    assertArrayEquals(
      arrayOf(NativeIntakeConstants.AUDIO_CAPTURE_RESOURCE),
      MicPermissionPolicy.filterGrantableResources(
        "$origin/",
        entry,
        arrayOf(
          NativeIntakeConstants.AUDIO_CAPTURE_RESOURCE,
          "android.webkit.resource.VIDEO_CAPTURE",
        ),
      ),
    )
    assertTrue(
      MicPermissionPolicy.filterGrantableResources(
        "$origin/",
        entry,
        arrayOf("android.webkit.resource.VIDEO_CAPTURE"),
      ).isEmpty()
    )
    assertTrue(
      MicPermissionPolicy.filterGrantableResources(
        "https://evil.example/",
        entry,
        arrayOf(NativeIntakeConstants.AUDIO_CAPTURE_RESOURCE),
      ).isEmpty()
    )

    assertEquals(
      MicPermissionPolicy.Status.GRANTED,
      MicPermissionPolicy.classifyStatus(true, true, false),
    )
    assertEquals(
      MicPermissionPolicy.Status.PROMPT,
      MicPermissionPolicy.classifyStatus(false, false, false),
    )
    assertEquals(
      MicPermissionPolicy.Status.PROMPT,
      MicPermissionPolicy.classifyStatus(false, true, true),
    )
    assertEquals(
      MicPermissionPolicy.Status.DENIED,
      MicPermissionPolicy.classifyStatus(false, true, false),
    )
  }

  @Test
  fun protocolParsesValidEnvelopesRejectsBadOnesAndExecutesStoreOps() {
    val store = ShareStagingStore(temp.root)
    val staged =
      requireNotNull(
        store.stageShare(
          IntentRouter.parseShareText(null, null, null),
          listOf(
            IncomingShareStream("hi.txt", "text/plain", "text/plain") {
              ByteArrayInputStream("hello".toByteArray(Charsets.UTF_8))
            }
          ),
          id = sampleId,
        ).action
      )

    val readReq =
      IntakeBridgeProtocol.parseRequest(
        """{"v":1,"id":"imp-1","op":"readShareItem","args":{"id":"${staged.id}","path":"hi.txt"}}"""
      ) as ParsedBridgeMessage.Request
    val readOp = readReq.op as IntakeOp.ReadShareItem
    assertEquals(0L, readOp.offset)
    assertEquals(NativeIntakeConstants.DEFAULT_READ_CHUNK_BYTES, readOp.length)
    val nullOptsReq =
      IntakeBridgeProtocol.parseRequest(
        """{"v":1,"id":"imp-1b","op":"readShareItem","args":{"id":"${staged.id}","path":"hi.txt","offset":null,"length":null}}"""
      ) as ParsedBridgeMessage.Request
    assertEquals(readOp, nullOptsReq.op)

    val readReply =
      StrictJson.parse(IntakeBridgeProtocol.executeReadShareItem("imp-1", readOp, store))
        as JsonValue.Obj
    assertEquals(JsonValue.Bool(true), readReply["ok"])
    val result = readReply["result"] as JsonValue.Obj
    assertEquals(JsonValue.Str("aGVsbG8="), result["base64"])
    assertEquals(JsonValue.IntVal(5L), result["bytesRead"])
    assertEquals(JsonValue.Bool(true), result["eof"])

    val clearReq =
      IntakeBridgeProtocol.parseRequest(
        """{"v":1,"id":"imp-2","op":"clearShare","args":{"id":"${staged.id}"}}"""
      ) as ParsedBridgeMessage.Request
    val clearReply =
      StrictJson.parse(
        IntakeBridgeProtocol.executeClearShare("imp-2", clearReq.op as IntakeOp.ClearShare, store)
      ) as JsonValue.Obj
    assertEquals(JsonValue.Bool(true), (clearReply["result"] as JsonValue.Obj)["deleted"])

    val invalid =
      listOf(
        """{"v":2,"id":"1","op":"ready","args":{}}""",
        """{"v":1,"id":"1","op":"ready","args":{},"extra":1}""",
        """{"v":1,"id":"1","op":"ready","args":{"pairing_id":"x"}}""",
        """{"v":1,"id":"1","op":"ready","args":{"__proto__":{}}}""",
        """{"v":1,"id":"1","op":"unknown","args":{}}""",
        """{"v":1,"id":"1","op":"readShareItem","args":{"id":"$sampleId","path":"../x"}}""",
        """{"v":1,"id":"1","op":"readShareItem","args":{"id":"$sampleId","path":"hi.txt","offset":1.5}}""",
        """{"v":1,"id":"1","op":"readShareItem","args":{"id":"$sampleId","path":"hi.txt","length":0}}""",
        """{"v":1,"id":"1","op":"clearShare","args":{"id":"not-a-uuid"}}""",
      )
    for (msg in invalid) {
      assertTrue(
        "expected failure for $msg",
        IntakeBridgeProtocol.parseRequest(msg) is ParsedBridgeMessage.Failure,
      )
    }
  }

  @Test
  fun rateLimiterEnforcesBurstAndRefills() {
    var now = 0L
    val limiter = TokenBucketRateLimiter(ratePerSecond = 30.0, burst = 60.0, clockNanos = { now })
    repeat(60) { assertTrue(limiter.tryAcquire()) }
    assertFalse(limiter.tryAcquire())
    now += 100_000_000L // 0.1s -> 3 tokens
    repeat(3) { assertTrue(limiter.tryAcquire()) }
    assertFalse(limiter.tryAcquire())
  }
}
