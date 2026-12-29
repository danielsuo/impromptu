package `is`.suo.impromptu

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.nio.file.Files
import java.util.Base64
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class ShareStagingStoreTest {
  @get:Rule val temp = TemporaryFolder()

  private fun streamOf(
    name: String?,
    mime: String?,
    bytes: ByteArray,
    intentMime: String? = "*/*",
  ) = IncomingShareStream(name, mime, intentMime) { ByteArrayInputStream(bytes) }

  @Test
  fun textOnlyShareCreatesNoStagingDirAndEmptyShareReturnsNull() {
    val store = ShareStagingStore(temp.root)
    val empty = store.stageShare(IntentRouter.parseShareText("   ", null, null), emptyList())
    assertNull(empty.action)
    assertFalse(store.rootDir.exists())

    val textOnly =
      store.stageShare(
        IntentRouter.parseShareText("https://example.com", "Example", null),
        emptyList(),
      )
    val action = requireNotNull(textOnly.action)
    assertEquals("https://example.com", action.url)
    assertEquals("Example", action.title)
    assertTrue(action.items.isEmpty())
    assertFalse(File(store.rootDir, action.id).exists())
  }

  @Test
  fun stagesMixedMultiShareWithCollisionsAndTraversalSafely() {
    val store = ShareStagingStore(temp.root)
    val pdfBytes = "%PDF-1.7 sample".toByteArray(Charsets.UTF_8)
    val result =
      store.stageShare(
        parsedText = IntentRouter.parseShareText("Photos + doc", "Trip", null),
        streams =
          listOf(
            streamOf("IMG_1.jpg", "image/jpeg", byteArrayOf(1, 2, 3)),
            streamOf("IMG_1.jpg", "image/jpeg", byteArrayOf(4, 5)),
            streamOf("../../evil.png", "image/png", byteArrayOf(6, 7, 8, 9)),
            streamOf(null, "application/pdf", pdfBytes),
            streamOf("memo.m4a", "audio/mp4", byteArrayOf(10, 11)),
          ),
        nowMs = 1_000_000L,
      )
    assertEquals(0, result.skippedItems)
    val action = requireNotNull(result.action)
    assertEquals(5, action.items.size)
    assertEquals(
      listOf("IMG_1.jpg", "IMG_1-2.jpg", "evil.png", "attachment-4.pdf", "memo.m4a"),
      action.items.map { it.path },
    )
    assertEquals("IMG_1.jpg", action.items[1].name)
    assertFalse(File(temp.root, "evil.png").exists())
    assertTrue(File(store.rootDir, "${action.id}/evil.png").isFile)
    assertTrue(File(store.rootDir, "${action.id}/.manifest.json").isFile)

    // Chunked read reconstructs exact bytes and handles offset == size cleanly.
    val out = ByteArrayOutputStream()
    var offset = 0L
    while (true) {
      val chunk = store.readShareItem(action.id, "attachment-4.pdf", offset = offset, length = 4)
      assertEquals("application/pdf", chunk.mime)
      assertEquals("attachment-4.pdf", chunk.name)
      assertEquals(pdfBytes.size.toLong(), chunk.size)
      out.write(Base64.getDecoder().decode(chunk.base64))
      offset += chunk.bytesRead
      if (chunk.eof) break
    }
    assertArrayEquals(pdfBytes, out.toByteArray())

    val atEof =
      store.readShareItem(
        action.id,
        "attachment-4.pdf",
        offset = pdfBytes.size.toLong(),
        length = 16,
      )
    assertEquals("", atEof.base64)
    assertEquals(0, atEof.bytesRead)
    assertTrue(atEof.eof)

    assertTrue(store.clearShare(action.id))
    assertFalse(File(store.rootDir, action.id).exists())
    assertFalse(store.clearShare(action.id))
  }

  @Test
  fun enforcesItemCountPerItemAndTotalByteCapsWithoutLeavingPartials() {
    val store =
      ShareStagingStore(
        cacheDir = temp.root,
        maxItems = 10,
        maxItemBytes = 100L,
        maxTotalBytes = 150L,
      )
    val result =
      store.stageShare(
        parsedText = IntentRouter.parseShareText(null, null, null),
        streams =
          listOf(
            streamOf("ok1.bin", "application/octet-stream", ByteArray(80) { 1 }),
            streamOf("too-big.bin", "application/octet-stream", ByteArray(101) { 2 }),
            streamOf("over-total.bin", "application/octet-stream", ByteArray(71) { 3 }),
            streamOf("ok2.bin", "application/octet-stream", ByteArray(70) { 4 }),
            streamOf("after-full.bin", "application/octet-stream", ByteArray(1) { 5 }),
          ),
      )
    val action = requireNotNull(result.action)
    assertEquals(listOf("ok1.bin", "ok2.bin"), action.items.map { it.path })
    assertEquals(150L, action.items.sumOf { it.size })
    assertEquals(3, result.skippedItems)
    assertFalse(File(store.rootDir, "${action.id}/too-big.bin").exists())
    assertFalse(File(store.rootDir, "${action.id}/over-total.bin").exists())

    // > 10 items are capped at 10.
    val many = (1..14).map { streamOf("f$it.txt", "text/plain", byteArrayOf(it.toByte())) }
    val manyResult = store.stageShare(IntentRouter.parseShareText(null, null, null), many)
    assertEquals(10, requireNotNull(manyResult.action).items.size)
    assertEquals(4, manyResult.skippedItems)

    // Verify canonical defaults match 10 items, 25 MiB/item, 50 MiB total.
    assertEquals(10, NativeIntakeConstants.MAX_SHARE_ITEMS)
    assertEquals(25L * 1024L * 1024L, NativeIntakeConstants.MAX_ITEM_BYTES)
    assertEquals(50L * 1024L * 1024L, NativeIntakeConstants.MAX_TOTAL_BYTES)
  }

  @Test
  fun handlesNullThrowingAndZeroReadStreamsAndCleansUpEmptyTempDir() {
    val store = ShareStagingStore(temp.root)
    val zeroStream =
      object : InputStream() {
        override fun read(): Int = 0
        override fun read(b: ByteArray, off: Int, len: Int): Int = 0
      }
    val result =
      store.stageShare(
        parsedText = IntentRouter.parseShareText(null, null, null),
        streams =
          listOf(
            IncomingShareStream("null.txt", "text/plain", "text/plain") { null },
            IncomingShareStream("boom.txt", "text/plain", "text/plain") {
              throw SecurityException("revoked")
            },
            IncomingShareStream("io.txt", "text/plain", "text/plain") {
              object : InputStream() {
                override fun read(): Int = throw IOException("broken pipe")
              }
            },
            IncomingShareStream("stall.txt", "text/plain", "text/plain") { zeroStream },
          ),
      )
    assertNull(result.action)
    assertEquals(4, result.skippedItems)
    assertTrue(store.rootDir.listFiles().orEmpty().isEmpty())
  }

  @Test
  fun stagesOverflowTextAsSharedTextFileOrTruncatesWhenSlotsFull() {
    val store = ShareStagingStore(temp.root)
    val large = "A".repeat(NativeIntakeConstants.MAX_INLINE_TEXT_BYTES + 128)
    val staged = store.stageShare(IntentRouter.parseShareText(large, "Long", null), emptyList())
    val action = requireNotNull(staged.action)
    assertNull(action.text)
    assertEquals(1, action.items.size)
    assertEquals("shared-text.txt", action.items[0].path)
    assertEquals("text/plain", action.items[0].mime)
    assertEquals(large.length.toLong(), action.items[0].size)

    val fullStreams = (1..10).map { streamOf("f$it.txt", "text/plain", byteArrayOf(1)) }
    val full = store.stageShare(IntentRouter.parseShareText(large, "Long", null), fullStreams)
    val fullAction = requireNotNull(full.action)
    assertEquals(10, fullAction.items.size)
    assertNotNull(fullAction.text)
    assertEquals(NativeIntakeConstants.MAX_INLINE_TEXT_BYTES, fullAction.text!!.length)
  }

  @Test
  fun rejectsTraversalManifestUnlistedAndSymlinkedReads() {
    val store = ShareStagingStore(temp.root)
    val secret = temp.newFile("secret.txt").apply { writeText("top-secret") }
    val result =
      store.stageShare(
        IntentRouter.parseShareText(null, null, null),
        listOf(streamOf("note.txt", "text/plain", "hello".toByteArray())),
      )
    val id = requireNotNull(result.action).id
    val shareDir = File(store.rootDir, id)
    File(shareDir, "unlisted.txt").writeText("rogue")

    assertThrows(ShareStoreException::class.java) {
      store.readShareItem("../$id", "note.txt")
    }
    assertThrows(ShareStoreException::class.java) {
      store.readShareItem(id, "../secret.txt")
    }
    assertThrows(ShareStoreException::class.java) {
      store.readShareItem(id, ".manifest.json")
    }
    assertThrows(ShareStoreException::class.java) {
      store.readShareItem(id, "unlisted.txt")
    }
    assertThrows(ShareStoreException::class.java) {
      store.readShareItem(id, "note.txt", offset = 6L)
    }
    assertThrows(ShareStoreException::class.java) {
      store.readShareItem(id, "note.txt", length = NativeIntakeConstants.MAX_READ_CHUNK_BYTES + 1)
    }

    // Replace staged file with a symlink pointing outside the cache dir.
    val noteFile = File(shareDir, "note.txt")
    assertTrue(noteFile.delete())
    Files.createSymbolicLink(noteFile.toPath(), secret.toPath())
    assertThrows(ShareStoreException::class.java) {
      store.readShareItem(id, "note.txt")
    }
    // Clearing the share removes the symlink without deleting the target file.
    assertTrue(store.clearShare(id))
    assertTrue(secret.isFile)
    assertEquals("top-secret", secret.readText())
  }

  @Test
  fun sweepsExpiredSharesAndStaleTempDirsOlderThan24Hours() {
    val store = ShareStagingStore(temp.root)
    val t0 = 1_700_000_000_000L
    val old =
      requireNotNull(
        store.stageShare(
          IntentRouter.parseShareText(null, null, null),
          listOf(streamOf("old.txt", "text/plain", "old".toByteArray())),
          nowMs = t0,
        ).action
      )
    val fresh =
      requireNotNull(
        store.stageShare(
          IntentRouter.parseShareText(null, null, null),
          listOf(streamOf("fresh.txt", "text/plain", "fresh".toByteArray())),
          nowMs = t0 + 10_000L,
        ).action
      )
    val staleTmp = File(store.rootDir, ".tmp-orphan").apply {
      mkdirs()
      setLastModified(t0)
    }

    // Exactly 24h is retained; 24h + 1ms is swept.
    assertEquals(0, store.sweepExpired(t0 + NativeIntakeConstants.SHARE_TTL_MS))
    assertEquals(2, store.sweepExpired(t0 + NativeIntakeConstants.SHARE_TTL_MS + 1L))
    assertFalse(File(store.rootDir, old.id).exists())
    assertFalse(staleTmp.exists())
    assertTrue(File(store.rootDir, fresh.id).isDirectory)
  }
}
