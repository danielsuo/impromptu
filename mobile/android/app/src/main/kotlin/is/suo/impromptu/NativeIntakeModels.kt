package `is`.suo.impromptu

import java.net.URI
import java.net.URISyntaxException
import java.util.Locale

/** Canonical constants shared with the iOS `ImpNativeIntake` contract and `specs/mobile-native.md`. */
internal object NativeIntakeConstants {
  const val ZONE_A_SCHEME = "https"
  const val ZONE_A_HOST = "appassets.androidplatform.net"
  const val ZONE_A_ORIGIN = "https://appassets.androidplatform.net"
  const val ZONE_A_ENTRY_URL = "https://appassets.androidplatform.net/index.html"

  const val BRIDGE_VERSION = 1L
  const val BRIDGE_LISTENER_NAME = "__impNativeIntake"
  const val BRIDGE_EVENT_NAME = "imp:native-action"
  const val MAX_ENVELOPE_BYTES = 64 * 1024
  const val MAX_ENVELOPE_DEPTH = 16
  const val MAX_REQUEST_ID_LENGTH = 128

  const val SHARES_DIR_NAME = "imp_shares"
  const val MANIFEST_FILE_NAME = ".manifest.json"
  const val TEMP_DIR_PREFIX = ".tmp-"
  const val OVERFLOW_TEXT_FILE_NAME = "shared-text.txt"

  const val MAX_SHARE_ITEMS = 10
  const val MAX_ITEM_BYTES = 25L * 1024L * 1024L
  const val MAX_TOTAL_BYTES = 50L * 1024L * 1024L
  const val COPY_BUFFER_BYTES = 64 * 1024
  const val MAX_INLINE_TEXT_BYTES = 32 * 1024
  const val MAX_TITLE_BYTES = 512
  const val MAX_URL_BYTES = 8 * 1024
  const val MAX_FILENAME_BYTES = 128
  const val MAX_MIME_LENGTH = 127
  const val SHARE_TTL_MS = 24L * 60L * 60L * 1000L

  const val DEFAULT_READ_CHUNK_BYTES = 1_048_576
  const val MAX_READ_CHUNK_BYTES = 2_097_152
  const val MAX_PENDING_ACTIONS = 32
  const val MAX_RECENT_DELIVERED_IDS = 128

  const val ACTION_VIEW = "android.intent.action.VIEW"
  const val ACTION_SEND = "android.intent.action.SEND"
  const val ACTION_SEND_MULTIPLE = "android.intent.action.SEND_MULTIPLE"
  const val EXTRA_INTENT_CONSUMED = "is.suo.impromptu.extra.INTENT_CONSUMED"
  const val STATE_PENDING_ACTIONS = "is.suo.impromptu.state.PENDING_ACTIONS"
  const val PREFS_NAME = "imp_native_intake"
  const val PREF_MIC_REQUESTED = "mic_permission_requested"

  const val DEFAULT_MIME = "application/octet-stream"
  const val AUDIO_CAPTURE_RESOURCE = "android.webkit.resource.AUDIO_CAPTURE"
}

/** Supported home-screen app icon long-press quick actions. */
internal enum class ShortcutAction(val wireName: String, val shortcutId: String) {
  RECORD("record", "shortcut_record"),
  CAPTURE("capture", "shortcut_capture"),
  SEARCH("search", "shortcut_search");

  companion object {
    fun fromWireName(raw: String?): ShortcutAction? =
      entries.firstOrNull { it.wireName == raw }

    fun fromShortcutId(raw: String?): ShortcutAction? =
      entries.firstOrNull { it.shortcutId == raw }
  }
}

/** Metadata for one attachment staged inside `cacheDir/imp_shares/<id>/<path>`. */
internal data class SharedItem(
  val mime: String,
  val name: String,
  val size: Long,
  val path: String,
) {
  fun toJson(): JsonValue.Obj =
    JsonValue.Obj(
      linkedMapOf(
        "mime" to JsonValue.Str(mime),
        "name" to JsonValue.Str(name),
        "size" to JsonValue.IntVal(size),
        "path" to JsonValue.Str(path),
      )
    )

  companion object {
    fun fromJson(value: JsonValue): SharedItem? {
      val obj = value as? JsonValue.Obj ?: return null
      val mime = (obj["mime"] as? JsonValue.Str)?.value ?: return null
      val name = (obj["name"] as? JsonValue.Str)?.value ?: return null
      val size = (obj["size"] as? JsonValue.IntVal)?.value ?: return null
      val path = (obj["path"] as? JsonValue.Str)?.value ?: return null
      if (size < 0L || size > NativeIntakeConstants.MAX_ITEM_BYTES) return null
      if (!IntentRouter.isSafeRelativeFileName(path)) return null
      if (name.isEmpty() || !IntentRouter.isValidConcreteMime(mime)) return null
      return SharedItem(mime = mime, name = name, size = size, path = path)
    }
  }
}

/** Canonical action payload emitted across the native-to-web bridge. */
internal sealed interface NativeAction {
  data class Shortcut(val action: ShortcutAction) : NativeAction

  data class Share(
    val id: String,
    val text: String?,
    val url: String?,
    val title: String?,
    val items: List<SharedItem>,
  ) : NativeAction

  fun toJson(): JsonValue.Obj =
    when (this) {
      is Shortcut ->
        JsonValue.Obj(
          linkedMapOf(
            "type" to JsonValue.Str("shortcut"),
            "action" to JsonValue.Str(action.wireName),
          )
        )
      is Share -> {
        val map = LinkedHashMap<String, JsonValue>()
        map["type"] = JsonValue.Str("share")
        map["id"] = JsonValue.Str(id)
        if (text != null) map["text"] = JsonValue.Str(text)
        if (url != null) map["url"] = JsonValue.Str(url)
        if (title != null) map["title"] = JsonValue.Str(title)
        map["items"] = JsonValue.Arr(items.map { it.toJson() })
        JsonValue.Obj(map)
      }
    }

  companion object {
    fun fromJson(value: JsonValue): NativeAction? {
      val obj = value as? JsonValue.Obj ?: return null
      return when ((obj["type"] as? JsonValue.Str)?.value) {
        "shortcut" -> {
          val action = ShortcutAction.fromWireName((obj["action"] as? JsonValue.Str)?.value)
            ?: return null
          Shortcut(action)
        }
        "share" -> {
          val id = (obj["id"] as? JsonValue.Str)?.value ?: return null
          if (!IntentRouter.isValidShareId(id)) return null
          val text = (obj["text"] as? JsonValue.Str)?.value
          if (obj["text"] != null && text == null) return null
          val url = (obj["url"] as? JsonValue.Str)?.value
          if (obj["url"] != null && (url == null || IntentRouter.validateExternalHttpUrl(url) == null)) {
            return null
          }
          val title = (obj["title"] as? JsonValue.Str)?.value
          if (obj["title"] != null && title == null) return null
          val rawItems = (obj["items"] as? JsonValue.Arr)?.items ?: return null
          if (rawItems.size > NativeIntakeConstants.MAX_SHARE_ITEMS) return null
          val items = rawItems.map { SharedItem.fromJson(it) ?: return null }
          Share(id = id, text = text, url = url, title = title, items = items)
        }
        else -> null
      }
    }
  }
}

/** Parsed text fields from an incoming `ACTION_SEND` or `ACTION_SEND_MULTIPLE` intent. */
internal class ParsedShareText(
  val inlineText: String?,
  val overflowTextBytes: ByteArray?,
  val url: String?,
  val title: String?,
)

/** Pure boundary validation and parsing helpers for shortcuts, shares, URLs, MIMEs, and names. */
internal object IntentRouter {
  private val UUID_REGEX =
    Regex("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
  private val MIME_TOKEN_REGEX = Regex("^[a-z0-9][a-z0-9!#$&^_.+-]*$")
  private val ALLOWED_MIME_TOP_LEVEL =
    setOf("application", "audio", "font", "image", "message", "model", "text", "video")
  private val URL_CANDIDATE_REGEX = Regex("(?i)https?://[^\\s<>\"'`]+")
  private val TRAILING_URL_PUNCT = charArrayOf('.', ',', ';', ':', '!', '?', ')', ']', '}')
  private val UNSAFE_FILENAME_CHARS = setOf('/', '\\', '<', '>', ':', '"', '|', '?', '*')

  private val MIME_DEFAULT_EXT =
    mapOf(
      "text/plain" to "txt",
      "text/markdown" to "md",
      "text/csv" to "csv",
      "text/html" to "html",
      "application/pdf" to "pdf",
      "application/json" to "json",
      "application/zip" to "zip",
      "image/jpeg" to "jpg",
      "image/png" to "png",
      "image/webp" to "webp",
      "image/gif" to "gif",
      "image/heic" to "heic",
      "image/heif" to "heif",
      "audio/mpeg" to "mp3",
      "audio/mp4" to "m4a",
      "audio/x-m4a" to "m4a",
      "audio/ogg" to "ogg",
      "audio/opus" to "opus",
      "audio/wav" to "wav",
      "audio/x-wav" to "wav",
      "audio/webm" to "webm",
      "audio/3gpp" to "3gp",
      "audio/amr" to "amr",
      "audio/flac" to "flac",
      "video/mp4" to "mp4",
      "video/webm" to "webm",
    )

  /**
   * Decides whether an Activity intent should be processed, preventing replay on configuration
   * changes, activity recreation, already-consumed intents, and Recents-history relaunches.
   */
  fun shouldConsumeIntent(
    isColdStart: Boolean,
    hasSavedInstanceState: Boolean,
    alreadyConsumed: Boolean,
    launchedFromHistory: Boolean,
  ): Boolean {
    if (alreadyConsumed || launchedFromHistory) return false
    if (isColdStart && hasSavedInstanceState) return false
    return true
  }

  /** Parses `impromptu://action/{record,capture,search}` into a [ShortcutAction]. */
  fun parseShortcutUri(rawUri: String?): ShortcutAction? {
    val trimmed = rawUri?.trim()?.takeIf { it.isNotEmpty() && it.length <= 256 } ?: return null
    val uri =
      try {
        URI(trimmed)
      } catch (_: URISyntaxException) {
        return null
      }
    if (!uri.scheme.equals("impromptu", ignoreCase = true)) return null
    if (!uri.host.equals("action", ignoreCase = true)) return null
    if (uri.rawUserInfo != null || uri.port != -1) return null
    if (uri.rawQuery != null || uri.rawFragment != null) return null
    val path = uri.rawPath ?: return null
    if (!path.startsWith('/')) return null
    val segment = path.removePrefix("/").removeSuffix("/")
    if (segment.contains('/') || segment.isEmpty()) return null
    return ShortcutAction.fromWireName(segment.lowercase(Locale.ROOT))
  }

  /** Resolves a shortcut intent from `ACTION_VIEW` URI (or explicit `shortcut_id` fallback). */
  fun parseShortcutIntent(
    action: String?,
    dataUri: String?,
    shortcutIdExtra: String? = null,
  ): ShortcutAction? {
    if (action == NativeIntakeConstants.ACTION_VIEW) {
      parseShortcutUri(dataUri)?.let { return it }
    }
    if (action == NativeIntakeConstants.ACTION_VIEW && dataUri == null) {
      return ShortcutAction.fromShortcutId(shortcutIdExtra)
    }
    return null
  }

  fun isShareAction(action: String?): Boolean =
    action == NativeIntakeConstants.ACTION_SEND ||
      action == NativeIntakeConstants.ACTION_SEND_MULTIPLE

  fun isValidShareId(id: String?): Boolean = id != null && UUID_REGEX.matches(id)

  /**
   * Allows strictly external `content://` URIs. Rejects `file://` (prevents arbitrary reads of
   * app-private files from exported share intents) and authorities owned by this app's package.
   */
  fun isAllowedStreamUri(scheme: String?, authority: String?, ownPackageName: String): Boolean {
    if (!scheme.equals("content", ignoreCase = true)) return false
    // Strip optional Android multi-user `userId@` prefix before checking provider ownership.
    val auth =
      authority
        ?.trim()
        ?.substringAfterLast('@')
        ?.lowercase(Locale.ROOT)
        ?.takeIf { it.isNotEmpty() }
        ?: return false
    val own = ownPackageName.trim().lowercase(Locale.ROOT)
    if (own.isNotEmpty() && (auth == own || auth.startsWith("$own."))) return false
    return true
  }

  /** Validates a credential-free `http://` or `https://` URL within [MAX_URL_BYTES]. */
  fun validateExternalHttpUrl(raw: String?): String? {
    val candidate = raw?.trim()?.takeIf { it.isNotEmpty() } ?: return null
    if (candidate.any { it.code <= 0x20 || it.code == 0x7F }) return null
    if (candidate.length > NativeIntakeConstants.MAX_URL_BYTES ||
      candidate.toByteArray(Charsets.UTF_8).size > NativeIntakeConstants.MAX_URL_BYTES
    ) {
      return null
    }
    val uri =
      try {
        URI(candidate)
      } catch (_: URISyntaxException) {
        return null
      }
    val scheme = uri.scheme?.lowercase(Locale.ROOT) ?: return null
    if (scheme != "http" && scheme != "https") return null
    if (uri.rawUserInfo != null) return null
    val host = uri.host?.takeIf { it.isNotEmpty() } ?: return null
    if (host.contains('\\')) return null
    return candidate
  }

  /**
   * Extracts normalized inline text (or overflow bytes when > 32 KiB), the first valid
   * credential-free `http(s)` URL, and a bounded title (<= 512 UTF-8 bytes).
   */
  fun parseShareText(rawText: String?, rawSubject: String?, rawTitle: String?): ParsedShareText {
    val normalizedTitle =
      listOf(rawSubject, rawTitle)
        .firstNotNullOfOrNull { cleanSingleLine(it) }
        ?.let { truncateUtf8(it, NativeIntakeConstants.MAX_TITLE_BYTES) }
        ?.takeIf { it.isNotEmpty() }

    val cleanedText =
      rawText
        ?.replace("\u0000", "")
        ?.trim()
        ?.takeIf { it.isNotEmpty() }

    if (cleanedText == null) {
      return ParsedShareText(
        inlineText = null,
        overflowTextBytes = null,
        url = null,
        title = normalizedTitle,
      )
    }

    val extractedUrl = extractFirstHttpUrl(cleanedText)
    val utf8 = cleanedText.toByteArray(Charsets.UTF_8)
    return if (utf8.size <= NativeIntakeConstants.MAX_INLINE_TEXT_BYTES) {
      ParsedShareText(
        inlineText = cleanedText,
        overflowTextBytes = null,
        url = extractedUrl,
        title = normalizedTitle,
      )
    } else {
      ParsedShareText(
        inlineText = null,
        overflowTextBytes = utf8,
        url = extractedUrl,
        title = normalizedTitle,
      )
    }
  }

  internal fun extractFirstHttpUrl(text: String): String? {
    // Cap scan window so a multi-megabyte shared text string stays fast to inspect.
    val scanSlice = if (text.length > 65_536) text.substring(0, 65_536) else text
    for (match in URL_CANDIDATE_REGEX.findAll(scanSlice)) {
      val raw = match.value
      var depth = 0
      var firstNegative = Int.MAX_VALUE
      for (i in raw.indices) {
        when (raw[i]) {
          '(' -> depth++
          ')' -> {
            depth--
            if (depth < 0 && firstNegative == Int.MAX_VALUE) firstNegative = i
          }
        }
      }
      var end = raw.length
      while (end > 0 && raw[end - 1] in TRAILING_URL_PUNCT) {
        if (raw[end - 1] == ')') {
          if (depth == 0 && firstNegative >= end) break
          depth++
        }
        end--
      }
      if (end > 0) {
        validateExternalHttpUrl(raw.substring(0, end))?.let { return it }
      }
    }
    return null
  }

  private fun cleanSingleLine(raw: String?): String? {
    if (raw == null) return null
    val sb = StringBuilder(raw.length.coerceAtMost(NativeIntakeConstants.MAX_TITLE_BYTES * 2))
    var prevSpace = true
    for (c in raw) {
      if (sb.length >= NativeIntakeConstants.MAX_TITLE_BYTES * 2) break
      if (c.code < 0x20 || c.code == 0x7F || c.isWhitespace()) {
        if (!prevSpace) {
          sb.append(' ')
          prevSpace = true
        }
      } else {
        sb.append(c)
        prevSpace = false
      }
    }
    return sb.toString().trim().takeIf { it.isNotEmpty() }
  }

  fun isValidConcreteMime(raw: String?): Boolean {
    if (raw == null || raw.isEmpty() || raw.length > NativeIntakeConstants.MAX_MIME_LENGTH) {
      return false
    }
    val slash = raw.indexOf('/')
    if (slash <= 0 || slash != raw.lastIndexOf('/') || slash == raw.length - 1) return false
    val type = raw.substring(0, slash)
    val subtype = raw.substring(slash + 1)
    if (type !in ALLOWED_MIME_TOP_LEVEL) return false
    return MIME_TOKEN_REGEX.matches(type) && MIME_TOKEN_REGEX.matches(subtype)
  }

  /** Normalizes a MIME type from `ContentResolver` (preferred) or `Intent.type`, never wildcard. */
  fun sanitizeMimeType(resolvedMime: String?, intentMime: String?): String {
    for (candidate in listOf(resolvedMime, intentMime)) {
      val base =
        candidate
          ?.substringBefore(';')
          ?.trim()
          ?.lowercase(Locale.ROOT)
          ?: continue
      if (isValidConcreteMime(base)) return base
    }
    return NativeIntakeConstants.DEFAULT_MIME
  }

  /** Checks that a share-relative file path is a single non-hidden, traversal-free basename. */
  fun isSafeRelativeFileName(path: String?): Boolean {
    if (path.isNullOrEmpty()) return false
    if (path.startsWith('.') || path.endsWith('.') || path.endsWith(' ')) return false
    if (path == "." || path == "..") return false
    if (path.length > NativeIntakeConstants.MAX_FILENAME_BYTES ||
      path.toByteArray(Charsets.UTF_8).size > NativeIntakeConstants.MAX_FILENAME_BYTES
    ) {
      return false
    }
    for (c in path) {
      if (c.code < 0x20 || c.code == 0x7F || c in UNSAFE_FILENAME_CHARS) return false
    }
    return true
  }

  /**
   * Produces a safe, non-hidden, collision-free basename (`<= 128` UTF-8 bytes) from an untrusted
   * `DISPLAY_NAME`, stripping directory traversal prefixes and recording the chosen name in
   * [usedLowerNames].
   */
  fun sanitizeFileName(
    rawName: String?,
    mime: String,
    fallbackIndex: Int,
    usedLowerNames: MutableSet<String>,
  ): String {
    val base = sanitizeBaseName(rawName, mime, fallbackIndex)
    val (stem, ext) = splitStemAndExtension(base)
    var candidate = fitName(stem, suffix = "", ext = ext)
    var counter = 2
    while (candidate.lowercase(Locale.ROOT) in usedLowerNames) {
      candidate = fitName(stem, suffix = "-$counter", ext = ext)
      counter++
    }
    usedLowerNames.add(candidate.lowercase(Locale.ROOT))
    return candidate
  }

  internal fun sanitizeBaseName(rawName: String?, mime: String, fallbackIndex: Int): String {
    val leaf =
      rawName
        ?.replace('\u0000', '_')
        ?.let { s ->
          val idx = maxOf(s.lastIndexOf('/'), s.lastIndexOf('\\'))
          if (idx >= 0) s.substring(idx + 1) else s
        }
        ?.trim()
        .orEmpty()

    val cleaned = buildString(leaf.length.coerceAtMost(256)) {
      var i = 0
      while (i < leaf.length) {
        val c = leaf[i]
        when {
          c.code < 0x20 || c.code == 0x7F || c in UNSAFE_FILENAME_CHARS -> append('_')
          c.isHighSurrogate() -> {
            if (i + 1 < leaf.length && leaf[i + 1].isLowSurrogate()) {
              append(c)
              append(leaf[i + 1])
              i++
            } else {
              append('_')
            }
          }
          c.isLowSurrogate() -> append('_')
          else -> append(c)
        }
        i++
      }
    }.trimStart('.', ' ').trimEnd('.', ' ')

    if (cleaned.isNotEmpty() && cleaned != "." && cleaned != "..") {
      return cleaned
    }
    val ext = MIME_DEFAULT_EXT[mime] ?: "bin"
    return "attachment-${fallbackIndex.coerceAtLeast(1)}.$ext"
  }

  private fun splitStemAndExtension(name: String): Pair<String, String> {
    val dot = name.lastIndexOf('.')
    if (dot <= 0 || dot == name.length - 1) return name to ""
    val ext = name.substring(dot) // includes '.'
    if (ext.toByteArray(Charsets.UTF_8).size > 16) return name to ""
    return name.substring(0, dot) to ext
  }

  private fun fitName(stem: String, suffix: String, ext: String): String {
    val reserved = suffix.toByteArray(Charsets.UTF_8).size + ext.toByteArray(Charsets.UTF_8).size
    val maxStemBytes = (NativeIntakeConstants.MAX_FILENAME_BYTES - reserved).coerceAtLeast(1)
    val trimmedStem =
      truncateUtf8(stem, maxStemBytes).trimStart('.', ' ').trimEnd('.', ' ').ifEmpty { "f" }
    return trimmedStem + suffix + ext
  }

  /** Truncates [value] to at most [maxBytes] UTF-8 bytes without splitting surrogate pairs. */
  fun truncateUtf8(value: String, maxBytes: Int): String {
    if (maxBytes <= 0 || value.isEmpty()) return ""
    var bytes = 0
    var i = 0
    while (i < value.length) {
      val c = value[i]
      val charCount: Int
      val utf8Len: Int
      when {
        c.code <= 0x7F -> {
          charCount = 1
          utf8Len = 1
        }
        c.code <= 0x7FF -> {
          charCount = 1
          utf8Len = 2
        }
        c.isHighSurrogate() && i + 1 < value.length && value[i + 1].isLowSurrogate() -> {
          charCount = 2
          utf8Len = 4
        }
        else -> {
          charCount = 1
          utf8Len = 3
        }
      }
      if (bytes + utf8Len > maxBytes) break
      bytes += utf8Len
      i += charCount
    }
    return if (i == value.length) value else value.substring(0, i)
  }
}
