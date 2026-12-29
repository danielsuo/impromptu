package `is`.suo.impromptu

import java.net.URI
import java.net.URISyntaxException
import java.util.Locale

/** Origin, main-frame, and sandboxed-frame guard for the Android Zone A WebView. */
internal object FrameGuard {
  fun isZoneAOrigin(rawOrigin: String?): Boolean {
    val uri = parseStrictUri(rawOrigin) ?: return false
    if (!matchesZoneAAuthority(uri)) return false
    if (uri.rawQuery != null || uri.rawFragment != null) return false
    val path = uri.rawPath.orEmpty()
    return path.isEmpty() || path == "/"
  }

  fun isAllowedZoneAUrl(rawUrl: String?): Boolean {
    val uri = parseStrictUri(rawUrl) ?: return false
    if (!matchesZoneAAuthority(uri)) return false
    val rawPath = uri.rawPath.orEmpty()
    if (rawPath.contains('\\')) return false
    val decoded = uri.path ?: return false
    if (decoded.contains('\\') || decoded.any { it.code < 0x20 || it.code == 0x7F }) return false
    val segments = decoded.split('/').filter { it.isNotEmpty() }
    if (segments.any { it == "." || it == ".." }) return false
    val normalized = "/" + segments.joinToString("/") { it.lowercase(Locale.ROOT) }
    if (isSandboxedFramePath(normalized)) return false
    return true
  }

  fun isAuthorized(
    isMainFrame: Boolean,
    sourceOrigin: String?,
    currentWebViewUrl: String?,
  ): Boolean =
    isMainFrame && isZoneAOrigin(sourceOrigin) && isAllowedZoneAUrl(currentWebViewUrl)

  private fun isSandboxedFramePath(lowerPath: String): Boolean =
    lowerPath == "/api/frame" ||
      lowerPath.startsWith("/api/frame/") ||
      lowerPath == "/widget_frame" ||
      lowerPath.startsWith("/widget_frame/")

  private fun matchesZoneAAuthority(uri: URI): Boolean {
    if (!uri.scheme.equals(NativeIntakeConstants.ZONE_A_SCHEME, ignoreCase = true)) return false
    if (!uri.host.equals(NativeIntakeConstants.ZONE_A_HOST, ignoreCase = true)) return false
    if (uri.rawUserInfo != null) return false
    return uri.port == -1 || uri.port == 443
  }

  private fun parseStrictUri(raw: String?): URI? {
    if (raw.isNullOrEmpty() || raw.length > NativeIntakeConstants.MAX_URL_BYTES) return null
    if (raw.any { it.code <= 0x20 || it.code == 0x7F }) return null
    return try {
      URI(raw)
    } catch (_: URISyntaxException) {
      null
    }
  }
}

/** Confines Zone A `WebViewAssetLoader` paths to bundled `assets/www/` and assigns MIME types. */
internal object ZoneAAssetPath {
  private val MIME_BY_EXT =
    mapOf(
      "html" to "text/html",
      "js" to "text/javascript",
      "mjs" to "text/javascript",
      "css" to "text/css",
      "json" to "application/json",
      "webmanifest" to "application/manifest+json",
      "svg" to "image/svg+xml",
      "png" to "image/png",
      "jpg" to "image/jpeg",
      "jpeg" to "image/jpeg",
      "webp" to "image/webp",
      "gif" to "image/gif",
      "ico" to "image/x-icon",
      "woff" to "font/woff",
      "woff2" to "font/woff2",
      "txt" to "text/plain",
      "wasm" to "application/wasm",
    )

  /** Maps a path passed to a `WebViewAssetLoader` `"/"` handler into `"www/..."`, or null. */
  fun resolve(rawPath: String?): String? {
    if (rawPath == null) return null
    if (rawPath.isEmpty() || rawPath == "/") return "www/index.html"
    if (rawPath.contains('\\') || rawPath.any { it.code < 0x20 || it.code == 0x7F }) return null
    val trimmed = rawPath.removePrefix("/")
    if (trimmed.isEmpty()) return "www/index.html"
    if (trimmed.contains("//") || trimmed.endsWith('/')) return null
    val segments = trimmed.split('/')
    for (seg in segments) {
      if (seg.isEmpty() || seg == "." || seg == "..") return null
    }
    return "www/$trimmed"
  }

  fun mimeTypeFor(assetPath: String): String {
    val ext = assetPath.substringAfterLast('.', "").lowercase(Locale.ROOT)
    return MIME_BY_EXT[ext] ?: NativeIntakeConstants.DEFAULT_MIME
  }
}

/** Thread-safe token bucket matching the 30 calls/s (burst 60) bridge invariant. */
internal class TokenBucketRateLimiter(
  private val ratePerSecond: Double = 30.0,
  private val burst: Double = 60.0,
  private val clockNanos: () -> Long = System::nanoTime,
) {
  private var tokens = burst
  private var lastNanos = clockNanos()

  @Synchronized
  fun tryAcquire(): Boolean {
    val now = clockNanos()
    val elapsedNanos = (now - lastNanos).coerceAtLeast(0L)
    lastNanos = now
    tokens = minOf(burst, tokens + (elapsedNanos / 1_000_000_000.0) * ratePerSecond)
    if (tokens < 1.0) return false
    tokens -= 1.0
    return true
  }
}

/** Pure policy governing Android WebView `getUserMedia` microphone grants and status reporting. */
internal object MicPermissionPolicy {
  enum class Status(val wireName: String) {
    GRANTED("granted"),
    DENIED("denied"),
    PROMPT("prompt"),
  }

  fun filterGrantableResources(
    requestOrigin: String?,
    currentWebViewUrl: String?,
    requestedResources: Array<String>?,
  ): Array<String> {
    if (requestedResources.isNullOrEmpty()) return emptyArray()
    if (!FrameGuard.isAuthorized(
        isMainFrame = true,
        sourceOrigin = requestOrigin,
        currentWebViewUrl = currentWebViewUrl,
      )
    ) {
      return emptyArray()
    }
    return if (NativeIntakeConstants.AUDIO_CAPTURE_RESOURCE in requestedResources) {
      arrayOf(NativeIntakeConstants.AUDIO_CAPTURE_RESOURCE)
    } else {
      emptyArray()
    }
  }

  fun classifyStatus(
    hasPermission: Boolean,
    hasRequestedBefore: Boolean,
    shouldShowRationale: Boolean,
  ): Status =
    when {
      hasPermission -> Status.GRANTED
      !hasRequestedBefore || shouldShowRationale -> Status.PROMPT
      else -> Status.DENIED
    }
}

/** Typed `ImpNativeIntake` operations accepted over the `{ v: 1, id, op, args }` envelope. */
internal sealed interface IntakeOp {
  data object Ready : IntakeOp

  data object DrainPending : IntakeOp

  data class ReadShareItem(
    val shareId: String,
    val path: String,
    val offset: Long,
    val length: Int,
  ) : IntakeOp

  data class ClearShare(val shareId: String) : IntakeOp

  data object CheckMicrophonePermission : IntakeOp

  data object RequestMicrophonePermission : IntakeOp
}

internal sealed interface ParsedBridgeMessage {
  data class Request(val id: String, val op: IntakeOp) : ParsedBridgeMessage

  data class Failure(val id: String?, val code: String, val message: String) : ParsedBridgeMessage
}

/** Parses inbound `ImpNativeIntake` envelopes and encodes structured JSON replies. */
internal object IntakeBridgeProtocol {
  private val ENVELOPE_KEYS = setOf("v", "id", "op", "args")
  private val FORBIDDEN_CROSS_INSTANCE_KEYS =
    setOf("pairing_id", "pairingId", "instance_id", "instanceId")
  private val READ_KEYS = setOf("id", "path", "offset", "length")
  private val CLEAR_KEYS = setOf("id")

  fun parseRequest(raw: String?): ParsedBridgeMessage {
    if (raw == null) {
      return ParsedBridgeMessage.Failure(null, "invalid_envelope", "Empty bridge message.")
    }
    val parsed =
      try {
        StrictJson.parse(raw)
      } catch (e: JsonParseException) {
        return ParsedBridgeMessage.Failure(null, "invalid_envelope", e.message ?: "Invalid JSON.")
      }
    val obj =
      parsed as? JsonValue.Obj
        ?: return ParsedBridgeMessage.Failure(null, "invalid_envelope", "Envelope must be an object.")

    val id =
      (obj["id"] as? JsonValue.Str)
        ?.value
        ?.takeIf {
          it.isNotEmpty() &&
            it.length <= NativeIntakeConstants.MAX_REQUEST_ID_LENGTH &&
            it.none { ch -> ch.code < 0x20 || ch.code == 0x7F }
        }
        ?: return ParsedBridgeMessage.Failure(null, "invalid_envelope", "Missing or invalid request id.")

    if (!ENVELOPE_KEYS.containsAll(obj.entries.keys)) {
      return ParsedBridgeMessage.Failure(id, "invalid_envelope", "Unexpected envelope field.")
    }
    if ((obj["v"] as? JsonValue.IntVal)?.value != NativeIntakeConstants.BRIDGE_VERSION) {
      return ParsedBridgeMessage.Failure(id, "invalid_envelope", "Unsupported bridge version.")
    }
    val opName =
      (obj["op"] as? JsonValue.Str)?.value
        ?: return ParsedBridgeMessage.Failure(id, "invalid_envelope", "Missing bridge op.")
    val args =
      obj["args"] as? JsonValue.Obj
        ?: return ParsedBridgeMessage.Failure(id, "invalid_envelope", "args must be an object.")

    val forbidden = args.entries.keys.firstOrNull { it in FORBIDDEN_CROSS_INSTANCE_KEYS }
    if (forbidden != null) {
      return ParsedBridgeMessage.Failure(
        id,
        "invalid_envelope",
        "Cross-instance parameter '$forbidden' is forbidden.",
      )
    }

    return when (opName) {
      "ready" -> requireEmptyArgs(id, args, IntakeOp.Ready)
      "drainPending" -> requireEmptyArgs(id, args, IntakeOp.DrainPending)
      "checkMicrophonePermission" -> requireEmptyArgs(id, args, IntakeOp.CheckMicrophonePermission)
      "requestMicrophonePermission" ->
        requireEmptyArgs(id, args, IntakeOp.RequestMicrophonePermission)
      "readShareItem" -> parseReadShareItem(id, args)
      "clearShare" -> parseClearShare(id, args)
      else -> ParsedBridgeMessage.Failure(id, "invalid_envelope", "Unsupported op '$opName'.")
    }
  }

  fun executeReadShareItem(id: String, op: IntakeOp.ReadShareItem, store: ShareStagingStore): String =
    try {
      val chunk = store.readShareItem(op.shareId, op.path, op.offset, op.length)
      encodeOk(id, chunk.toJson())
    } catch (e: ShareStoreException) {
      encodeError(id, e.code, e.message ?: "Failed to read share item.")
    }

  fun executeClearShare(id: String, op: IntakeOp.ClearShare, store: ShareStagingStore): String =
    try {
      val deleted = store.clearShare(op.shareId)
      encodeOk(
        id,
        JsonValue.Obj(
          linkedMapOf(
            "ok" to JsonValue.Bool(true),
            "deleted" to JsonValue.Bool(deleted),
          )
        ),
      )
    } catch (e: ShareStoreException) {
      encodeError(id, e.code, e.message ?: "Failed to clear share.")
    }

  fun encodeOk(id: String, result: JsonValue): String =
    StrictJson.encode(
      JsonValue.Obj(
        linkedMapOf(
          "v" to JsonValue.IntVal(NativeIntakeConstants.BRIDGE_VERSION),
          "id" to JsonValue.Str(id),
          "ok" to JsonValue.Bool(true),
          "result" to result,
        )
      )
    )

  fun encodeError(id: String, code: String, message: String): String =
    StrictJson.encode(
      JsonValue.Obj(
        linkedMapOf(
          "v" to JsonValue.IntVal(NativeIntakeConstants.BRIDGE_VERSION),
          "id" to JsonValue.Str(id),
          "ok" to JsonValue.Bool(false),
          "error" to
            JsonValue.Obj(
              linkedMapOf(
                "code" to JsonValue.Str(code),
                "message" to JsonValue.Str(message),
              )
            ),
        )
      )
    )

  private fun requireEmptyArgs(id: String, args: JsonValue.Obj, op: IntakeOp): ParsedBridgeMessage =
    if (args.entries.isEmpty()) {
      ParsedBridgeMessage.Request(id, op)
    } else {
      ParsedBridgeMessage.Failure(id, "invalid_argument", "Unexpected arguments for operation.")
    }

  private fun parseReadShareItem(id: String, args: JsonValue.Obj): ParsedBridgeMessage {
    if (!READ_KEYS.containsAll(args.entries.keys)) {
      return ParsedBridgeMessage.Failure(id, "invalid_argument", "Unexpected readShareItem field.")
    }
    val shareId =
      (args["id"] as? JsonValue.Str)?.value?.takeIf { IntentRouter.isValidShareId(it) }
        ?: return ParsedBridgeMessage.Failure(id, "invalid_argument", "Invalid share id.")
    val path =
      (args["path"] as? JsonValue.Str)?.value?.takeIf { IntentRouter.isSafeRelativeFileName(it) }
        ?: return ParsedBridgeMessage.Failure(id, "invalid_argument", "Invalid share item path.")
    val offset =
      when (val rawOffset = args["offset"]) {
        null, JsonValue.Null -> 0L
        is JsonValue.IntVal ->
          if (rawOffset.value >= 0L) rawOffset.value
          else return ParsedBridgeMessage.Failure(id, "invalid_argument", "offset must be >= 0.")
        else ->
          return ParsedBridgeMessage.Failure(id, "invalid_argument", "offset must be an integer.")
      }
    val length =
      when (val rawLen = args["length"]) {
        null, JsonValue.Null -> NativeIntakeConstants.DEFAULT_READ_CHUNK_BYTES
        is JsonValue.IntVal ->
          if (rawLen.value in 1L..NativeIntakeConstants.MAX_READ_CHUNK_BYTES.toLong()) {
            rawLen.value.toInt()
          } else {
            return ParsedBridgeMessage.Failure(
              id,
              "invalid_argument",
              "length must be in 1..${NativeIntakeConstants.MAX_READ_CHUNK_BYTES}.",
            )
          }
        else ->
          return ParsedBridgeMessage.Failure(id, "invalid_argument", "length must be an integer.")
      }
    return ParsedBridgeMessage.Request(
      id,
      IntakeOp.ReadShareItem(shareId = shareId, path = path, offset = offset, length = length),
    )
  }

  private fun parseClearShare(id: String, args: JsonValue.Obj): ParsedBridgeMessage {
    if (!CLEAR_KEYS.containsAll(args.entries.keys)) {
      return ParsedBridgeMessage.Failure(id, "invalid_argument", "Unexpected clearShare field.")
    }
    val shareId =
      (args["id"] as? JsonValue.Str)?.value?.takeIf { IntentRouter.isValidShareId(it) }
        ?: return ParsedBridgeMessage.Failure(id, "invalid_argument", "Invalid share id.")
    return ParsedBridgeMessage.Request(id, IntakeOp.ClearShare(shareId))
  }
}
