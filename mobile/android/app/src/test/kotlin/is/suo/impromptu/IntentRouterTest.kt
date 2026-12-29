package `is`.suo.impromptu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class IntentRouterTest {
  @Test
  fun shouldConsumeIntentGuardsColdWarmRotationAndHistory() {
    // Fresh cold start and fresh warm resume are consumed.
    assertTrue(
      IntentRouter.shouldConsumeIntent(
        isColdStart = true,
        hasSavedInstanceState = false,
        alreadyConsumed = false,
        launchedFromHistory = false,
      )
    )
    assertTrue(
      IntentRouter.shouldConsumeIntent(
        isColdStart = false,
        hasSavedInstanceState = false,
        alreadyConsumed = false,
        launchedFromHistory = false,
      )
    )
    // Recreation (savedInstanceState != null), already-consumed, and Recents relaunch are skipped.
    assertFalse(
      IntentRouter.shouldConsumeIntent(
        isColdStart = true,
        hasSavedInstanceState = true,
        alreadyConsumed = false,
        launchedFromHistory = false,
      )
    )
    assertFalse(
      IntentRouter.shouldConsumeIntent(
        isColdStart = true,
        hasSavedInstanceState = false,
        alreadyConsumed = true,
        launchedFromHistory = false,
      )
    )
    assertFalse(
      IntentRouter.shouldConsumeIntent(
        isColdStart = false,
        hasSavedInstanceState = false,
        alreadyConsumed = true,
        launchedFromHistory = false,
      )
    )
    assertFalse(
      IntentRouter.shouldConsumeIntent(
        isColdStart = true,
        hasSavedInstanceState = false,
        alreadyConsumed = false,
        launchedFromHistory = true,
      )
    )
  }

  @Test
  fun parsesShortcutUrisAndRejectsUnexpectedForms() {
    assertEquals(ShortcutAction.RECORD, IntentRouter.parseShortcutUri("impromptu://action/record"))
    assertEquals(
      ShortcutAction.CAPTURE,
      IntentRouter.parseShortcutUri("impromptu://action/capture"),
    )
    assertEquals(ShortcutAction.SEARCH, IntentRouter.parseShortcutUri("impromptu://action/search"))
    assertEquals(
      ShortcutAction.RECORD,
      IntentRouter.parseShortcutUri("IMPROMPTU://ACTION/record/"),
    )

    val rejected =
      listOf(
        null,
        "",
        "https://action/record",
        "impromptu://pair/record",
        "impromptu://action/unknown",
        "impromptu://action/record/extra",
        "impromptu://action/record?auto=1",
        "impromptu://action/record#frag",
        "impromptu://user@action/record",
        "impromptu://action:8080/record",
        "impromptu://action/",
      )
    for (uri in rejected) {
      assertNull("expected null for $uri", IntentRouter.parseShortcutUri(uri))
    }

    assertEquals(
      ShortcutAction.CAPTURE,
      IntentRouter.parseShortcutIntent(
        NativeIntakeConstants.ACTION_VIEW,
        null,
        "shortcut_capture",
      ),
    )
    assertNull(
      IntentRouter.parseShortcutIntent(
        NativeIntakeConstants.ACTION_SEND,
        "impromptu://action/record",
        null,
      )
    )
  }

  @Test
  fun extractsChromeAndYouTubeShareTextUrlAndTitle() {
    val chrome =
      IntentRouter.parseShareText(
        rawText = "https://example.com/article?id=42",
        rawSubject = "Great\n  Article",
        rawTitle = "Fallback Title",
      )
    assertEquals("https://example.com/article?id=42", chrome.inlineText)
    assertEquals("https://example.com/article?id=42", chrome.url)
    assertEquals("Great Article", chrome.title)
    assertNull(chrome.overflowTextBytes)

    val youtube =
      IntentRouter.parseShareText(
        rawText = "Watch this talk (https://youtu.be/abc123?t=10)!",
        rawSubject = "   ",
        rawTitle = "Talk Title",
      )
    assertEquals("https://youtu.be/abc123?t=10", youtube.url)
    assertEquals("Talk Title", youtube.title)

    val wiki =
      IntentRouter.parseShareText(
        rawText = "See https://en.wikipedia.org/wiki/Rust_(programming_language).",
        rawSubject = null,
        rawTitle = null,
      )
    assertEquals("https://en.wikipedia.org/wiki/Rust_(programming_language)", wiki.url)
    assertEquals(
      "https://example.com/",
      IntentRouter.extractFirstHttpUrl("https://example.com/" + ")".repeat(65_000)),
    )
    assertEquals(
      "https://example.com/a)b(c",
      IntentRouter.extractFirstHttpUrl("https://example.com/a)b(c)"),
    )

    val unsafe =
      IntentRouter.parseShareText(
        rawText = "javascript:alert(1) file:///etc/passwd https://user:pass@example.com/x content://a/b",
        rawSubject = null,
        rawTitle = null,
      )
    assertNull(unsafe.url)
  }

  @Test
  fun enforcesUrlTitleAndInlineTextByteLimits() {
    val longTitle = "é".repeat(400) // 800 UTF-8 bytes
    val parsedTitle = IntentRouter.parseShareText("note", longTitle, null)
    val titleBytes = requireNotNull(parsedTitle.title).toByteArray(Charsets.UTF_8)
    assertTrue(titleBytes.size <= NativeIntakeConstants.MAX_TITLE_BYTES)
    assertEquals(512, titleBytes.size)

    val longUrl = "https://example.com/" + "a".repeat(NativeIntakeConstants.MAX_URL_BYTES)
    assertNull(IntentRouter.validateExternalHttpUrl(longUrl))

    val exactText = "x".repeat(NativeIntakeConstants.MAX_INLINE_TEXT_BYTES)
    val exactParsed = IntentRouter.parseShareText(exactText, null, null)
    assertEquals(exactText, exactParsed.inlineText)
    assertNull(exactParsed.overflowTextBytes)

    val overText = "x".repeat(NativeIntakeConstants.MAX_INLINE_TEXT_BYTES + 1)
    val overParsed = IntentRouter.parseShareText(overText, null, null)
    assertNull(overParsed.inlineText)
    assertNotNull(overParsed.overflowTextBytes)
    assertEquals(
      NativeIntakeConstants.MAX_INLINE_TEXT_BYTES + 1,
      overParsed.overflowTextBytes!!.size,
    )
  }

  @Test
  fun allowsOnlyExternalContentStreamUris() {
    assertTrue(
      IntentRouter.isAllowedStreamUri(
        "content",
        "com.android.providers.media.documents",
        "is.suo.impromptu",
      )
    )
    assertFalse(IntentRouter.isAllowedStreamUri("file", "", "is.suo.impromptu"))
    assertFalse(IntentRouter.isAllowedStreamUri("file", "localhost", "is.suo.impromptu"))
    assertFalse(IntentRouter.isAllowedStreamUri("https", "example.com", "is.suo.impromptu"))
    assertFalse(IntentRouter.isAllowedStreamUri("content", null, "is.suo.impromptu"))
    assertFalse(IntentRouter.isAllowedStreamUri("content", "is.suo.impromptu", "is.suo.impromptu"))
    assertFalse(
      IntentRouter.isAllowedStreamUri(
        "content",
        "is.suo.impromptu.fileprovider",
        "is.suo.impromptu",
      )
    )
    assertFalse(
      IntentRouter.isAllowedStreamUri(
        "content",
        "0@is.suo.impromptu.fileprovider",
        "is.suo.impromptu",
      )
    )
    assertTrue(
      IntentRouter.isAllowedStreamUri(
        "content",
        "is.suo.impromptu2.provider",
        "is.suo.impromptu",
      )
    )
  }

  @Test
  fun sanitizesMimeTypesAndRejectsWildcards() {
    assertEquals("text/plain", IntentRouter.sanitizeMimeType("Text/Plain; charset=utf-8", "*/*"))
    assertEquals("audio/mp4", IntentRouter.sanitizeMimeType("audio/*", "audio/mp4"))
    assertEquals("application/pdf", IntentRouter.sanitizeMimeType(null, "application/pdf"))
    assertEquals("application/octet-stream", IntentRouter.sanitizeMimeType("*/*", "image/*"))
    assertEquals("application/octet-stream", IntentRouter.sanitizeMimeType("evil/type", null))
    assertEquals("application/octet-stream", IntentRouter.sanitizeMimeType("text/plain\r\nX:1", null))
  }

  @Test
  fun sanitizesFilenamesAgainstTraversalHiddenFilesCollisionsAndLength() {
    val used = HashSet<String>()
    assertEquals("evil", IntentRouter.sanitizeFileName("../../evil", "text/plain", 1, used))
    assertEquals("EVIL-2", IntentRouter.sanitizeFileName("..\\..\\EVIL", "text/plain", 2, used))
    assertEquals(
      "manifest.json",
      IntentRouter.sanitizeFileName(".manifest.json", "application/json", 3, used),
    )
    assertEquals(
      "attachment-4.m4a",
      IntentRouter.sanitizeFileName("..", "audio/mp4", 4, used),
    )
    assertEquals(
      "attachment-5.pdf",
      IntentRouter.sanitizeFileName(null, "application/pdf", 5, used),
    )
    assertEquals(
      "attachment-6.bin",
      IntentRouter.sanitizeFileName("dir/", "application/octet-stream", 6, used),
    )
    assertEquals(
      "a_b_c.png",
      IntentRouter.sanitizeFileName("a:b\u0000c.png", "image/png", 7, used),
    )
    assertEquals("photo.jpg", IntentRouter.sanitizeFileName("photo.jpg", "image/jpeg", 8, used))
    assertEquals("photo-2.jpg", IntentRouter.sanitizeFileName("photo.jpg", "image/jpeg", 9, used))

    val longName = "🎙".repeat(80) + ".webm"
    val truncated = IntentRouter.sanitizeFileName(longName, "audio/webm", 10, used)
    assertTrue(truncated.endsWith(".webm"))
    assertTrue(truncated.toByteArray(Charsets.UTF_8).size <= NativeIntakeConstants.MAX_FILENAME_BYTES)
    assertTrue(IntentRouter.isSafeRelativeFileName(truncated))

    assertFalse(IntentRouter.isSafeRelativeFileName(".manifest.json"))
    assertFalse(IntentRouter.isSafeRelativeFileName("../secret"))
    assertFalse(IntentRouter.isSafeRelativeFileName("sub/file.txt"))
    assertFalse(IntentRouter.isSafeRelativeFileName("sub\\file.txt"))
    assertFalse(IntentRouter.isSafeRelativeFileName("file."))
  }
}
