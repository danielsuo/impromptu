package `is`.suo.impromptu

import java.io.ByteArrayInputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.StandardCopyOption
import java.util.Base64
import java.util.Locale
import java.util.UUID

/** One candidate attachment stream supplied by the Android `ContentResolver` adapter. */
internal data class IncomingShareStream(
  val displayName: String?,
  val resolvedMime: String?,
  val intentMime: String?,
  val open: () -> InputStream?,
)

/** Outcome of staging an incoming share payload. */
internal data class StageShareResult(
  val action: NativeAction.Share?,
  val skippedItems: Int,
)

/** One base64-encoded slice returned by `ImpNativeIntake.readShareItem`. */
internal data class ReadChunkResult(
  val base64: String,
  val offset: Long,
  val bytesRead: Int,
  val size: Long,
  val eof: Boolean,
  val mime: String,
  val name: String,
) {
  fun toJson(): JsonValue.Obj =
    JsonValue.Obj(
      linkedMapOf(
        "base64" to JsonValue.Str(base64),
        "offset" to JsonValue.IntVal(offset),
        "bytesRead" to JsonValue.IntVal(bytesRead.toLong()),
        "size" to JsonValue.IntVal(size),
        "eof" to JsonValue.Bool(eof),
        "mime" to JsonValue.Str(mime),
        "name" to JsonValue.Str(name),
      )
    )
}

/** Typed failure surfaced by [ShareStagingStore] operations. */
internal class ShareStoreException(val code: String, message: String) : RuntimeException(message)

/**
 * Stages incoming share attachments inside `<cacheDir>/imp_shares/<uuid>/` with strict item-count,
 * per-item, and total byte caps, atomic directory publish, symlink/traversal confinement, chunked
 * reads, and 24-hour orphan cleanup.
 */
internal class ShareStagingStore(
  cacheDir: File,
  private val maxItems: Int = NativeIntakeConstants.MAX_SHARE_ITEMS,
  private val maxItemBytes: Long = NativeIntakeConstants.MAX_ITEM_BYTES,
  private val maxTotalBytes: Long = NativeIntakeConstants.MAX_TOTAL_BYTES,
  private val ttlMs: Long = NativeIntakeConstants.SHARE_TTL_MS,
) {
  val rootDir: File = File(cacheDir, NativeIntakeConstants.SHARES_DIR_NAME)

  fun stageShare(
    parsedText: ParsedShareText,
    streams: List<IncomingShareStream>,
    id: String = UUID.randomUUID().toString().lowercase(Locale.ROOT),
    nowMs: Long = System.currentTimeMillis(),
  ): StageShareResult {
    if (!IntentRouter.isValidShareId(id)) {
      throw ShareStoreException("invalid_argument", "Share id must be a canonical lowercase UUID.")
    }
    sweepExpired(nowMs)

    var skipped = 0
    val candidates = ArrayList<IncomingShareStream>(maxItems)
    if (streams.size > maxItems) {
      skipped += streams.size - maxItems
    }
    candidates.addAll(streams.take(maxItems))

    val overflowBytes = parsedText.overflowTextBytes
    if (candidates.isEmpty() && overflowBytes == null) {
      if (parsedText.inlineText == null && parsedText.url == null) {
        return StageShareResult(action = null, skippedItems = skipped)
      }
      return StageShareResult(
        action =
          NativeAction.Share(
            id = id,
            text = parsedText.inlineText,
            url = parsedText.url,
            title = parsedText.title,
            items = emptyList(),
          ),
        skippedItems = skipped,
      )
    }

    ensureRootDir()
    val tmpDir = File(rootDir, "${NativeIntakeConstants.TEMP_DIR_PREFIX}$id")
    val finalDir = File(rootDir, id)
    if (finalDir.exists() || Files.isSymbolicLink(finalDir.toPath())) {
      throw ShareStoreException("conflict", "Share id '$id' already exists.")
    }
    deleteTreeNoFollow(tmpDir)
    if (!tmpDir.mkdirs()) {
      throw ShareStoreException("io_error", "Failed to create share staging directory.")
    }

    var published = false
    try {
      val usedNames = HashSet<String>()
      val stagedItems = ArrayList<SharedItem>(maxItems)
      var totalBytes = 0L
      val buffer = ByteArray(NativeIntakeConstants.COPY_BUFFER_BYTES)

      candidates.forEachIndexed { idx, candidate ->
        val remaining = maxTotalBytes - totalBytes
        if (stagedItems.size >= maxItems || remaining <= 0L) {
          skipped++
          return@forEachIndexed
        }
        val item =
          stageOne(
            dir = tmpDir,
            candidate = candidate,
            fallbackIndex = idx + 1,
            usedNames = usedNames,
            maxAllowedBytes = minOf(maxItemBytes, remaining),
            buffer = buffer,
          )
        if (item == null) {
          skipped++
        } else {
          stagedItems.add(item)
          totalBytes += item.size
        }
      }

      var finalInlineText = parsedText.inlineText
      if (overflowBytes != null) {
        val remaining = maxTotalBytes - totalBytes
        var stagedOverflow = false
        if (stagedItems.size < maxItems && remaining > 0L) {
          val overflowCandidate =
            IncomingShareStream(
              displayName = NativeIntakeConstants.OVERFLOW_TEXT_FILE_NAME,
              resolvedMime = "text/plain",
              intentMime = "text/plain",
              open = { ByteArrayInputStream(overflowBytes) },
            )
          val item =
            stageOne(
              dir = tmpDir,
              candidate = overflowCandidate,
              fallbackIndex = stagedItems.size + 1,
              usedNames = usedNames,
              maxAllowedBytes = minOf(maxItemBytes, remaining),
              buffer = buffer,
            )
          if (item != null) {
            stagedItems.add(item)
            totalBytes += item.size
            stagedOverflow = true
          }
        }
        if (!stagedOverflow) {
          // Preserve a bounded inline prefix when no attachment slot or byte budget remains.
          finalInlineText =
            IntentRouter.truncateUtf8(
              String(overflowBytes, Charsets.UTF_8),
              NativeIntakeConstants.MAX_INLINE_TEXT_BYTES,
            )
        }
      }

      if (stagedItems.isEmpty()) {
        if (finalInlineText == null && parsedText.url == null) {
          return StageShareResult(action = null, skippedItems = skipped)
        }
        return StageShareResult(
          action =
            NativeAction.Share(
              id = id,
              text = finalInlineText,
              url = parsedText.url,
              title = parsedText.title,
              items = emptyList(),
            ),
          skippedItems = skipped,
        )
      }

      writeManifest(tmpDir, id, nowMs, stagedItems)
      try {
        Files.move(tmpDir.toPath(), finalDir.toPath(), StandardCopyOption.ATOMIC_MOVE)
      } catch (_: java.nio.file.AtomicMoveNotSupportedException) {
        Files.move(tmpDir.toPath(), finalDir.toPath())
      }
      finalDir.setLastModified(nowMs)
      published = true
      return StageShareResult(
        action =
          NativeAction.Share(
            id = id,
            text = finalInlineText,
            url = parsedText.url,
            title = parsedText.title,
            items = stagedItems,
          ),
        skippedItems = skipped,
      )
    } finally {
      if (!published) {
        deleteTreeNoFollow(tmpDir)
      }
    }
  }

  fun readShareItem(
    id: String,
    path: String,
    offset: Long = 0L,
    length: Int = NativeIntakeConstants.DEFAULT_READ_CHUNK_BYTES,
  ): ReadChunkResult {
    if (!IntentRouter.isValidShareId(id)) {
      throw ShareStoreException("invalid_argument", "Invalid share id.")
    }
    if (!IntentRouter.isSafeRelativeFileName(path)) {
      throw ShareStoreException("invalid_argument", "Invalid share item path.")
    }
    if (offset < 0L) {
      throw ShareStoreException("invalid_argument", "offset must be >= 0.")
    }
    if (length !in 1..NativeIntakeConstants.MAX_READ_CHUNK_BYTES) {
      throw ShareStoreException(
        "invalid_argument",
        "length must be in 1..${NativeIntakeConstants.MAX_READ_CHUNK_BYTES}.",
      )
    }

    val shareDir = resolveConfinedShareDir(id)
      ?: throw ShareStoreException("not_found", "Staged share not found.")
    val manifest = readManifest(shareDir, expectedId = id)
      ?: throw ShareStoreException("not_found", "Staged share manifest is missing or invalid.")
    val item = manifest.items.firstOrNull { it.path == path }
      ?: throw ShareStoreException("not_found", "Staged share item not found.")

    val target = File(shareDir, path)
    if (Files.isSymbolicLink(target.toPath()) ||
      !Files.isRegularFile(target.toPath(), LinkOption.NOFOLLOW_LINKS)
    ) {
      throw ShareStoreException("not_found", "Staged share item is not a regular file.")
    }
    try {
      val canonicalShare = shareDir.canonicalFile
      val canonicalTarget = target.canonicalFile
      if (canonicalTarget.parentFile != canonicalShare) {
        throw ShareStoreException("invalid_argument", "Share item path escapes staging directory.")
      }
      RandomAccessFile(canonicalTarget, "r").use { raf ->
        val actualSize = raf.length()
        if (actualSize > maxItemBytes) {
          throw ShareStoreException("invalid_state", "Staged share item exceeds size limit.")
        }
        if (offset > actualSize) {
          throw ShareStoreException("invalid_argument", "offset exceeds staged item size.")
        }
        if (offset == actualSize) {
          return ReadChunkResult(
            base64 = "",
            offset = offset,
            bytesRead = 0,
            size = actualSize,
            eof = true,
            mime = item.mime,
            name = item.name,
          )
        }
        val toRead = minOf(length.toLong(), actualSize - offset).toInt()
        val buf = ByteArray(toRead)
        raf.seek(offset)
        var readTotal = 0
        while (readTotal < toRead) {
          val n = raf.read(buf, readTotal, toRead - readTotal)
          if (n < 0) break
          readTotal += n
        }
        val slice = if (readTotal == buf.size) buf else buf.copyOf(readTotal)
        val encoded = Base64.getEncoder().encodeToString(slice)
        return ReadChunkResult(
          base64 = encoded,
          offset = offset,
          bytesRead = readTotal,
          size = actualSize,
          eof = offset + readTotal >= actualSize,
          mime = item.mime,
          name = item.name,
        )
      }
    } catch (_: IOException) {
      throw ShareStoreException("io_error", "Failed to read staged share item.")
    }
  }

  fun clearShare(id: String): Boolean {
    if (!IntentRouter.isValidShareId(id)) {
      throw ShareStoreException("invalid_argument", "Invalid share id.")
    }
    if (!rootDir.exists() || Files.isSymbolicLink(rootDir.toPath())) return false
    val candidate = File(rootDir, id)
    if (Files.isSymbolicLink(candidate.toPath())) {
      return candidate.delete()
    }
    val confined = resolveConfinedShareDir(id) ?: return false
    return deleteTreeNoFollow(confined)
  }

  /** Deletes staged share directories and leftover `.tmp-*` entries older than [ttlMs]. */
  fun sweepExpired(nowMs: Long = System.currentTimeMillis()): Int {
    if (!rootDir.exists() || Files.isSymbolicLink(rootDir.toPath()) || !rootDir.isDirectory) {
      return 0
    }
    val children = rootDir.listFiles() ?: return 0
    var removed = 0
    for (child in children) {
      val path = child.toPath()
      if (Files.isSymbolicLink(path)) {
        if (child.delete()) removed++
        continue
      }
      val timestampMs = readManifestTimestamp(child) ?: child.lastModified()
      if (nowMs - timestampMs > ttlMs) {
        if (deleteTreeNoFollow(child)) removed++
      }
    }
    return removed
  }

  private fun stageOne(
    dir: File,
    candidate: IncomingShareStream,
    fallbackIndex: Int,
    usedNames: MutableSet<String>,
    maxAllowedBytes: Long,
    buffer: ByteArray,
  ): SharedItem? {
    val mime = IntentRouter.sanitizeMimeType(candidate.resolvedMime, candidate.intentMime)
    val input =
      try {
        candidate.open()
      } catch (_: IOException) {
        null
      } catch (_: SecurityException) {
        null
      } catch (_: RuntimeException) {
        null
      } ?: return null

    val displayName =
      IntentRouter.sanitizeFileName(
        rawName = candidate.displayName,
        mime = mime,
        fallbackIndex = fallbackIndex,
        usedLowerNames = HashSet(),
      )
    val stagedName =
      IntentRouter.sanitizeFileName(
        rawName = candidate.displayName,
        mime = mime,
        fallbackIndex = fallbackIndex,
        usedLowerNames = usedNames,
      )
    val outFile = File(dir, stagedName)
    var succeeded = false
    var written = 0L
    try {
      input.use { ins ->
        if (outFile.canonicalFile.parentFile != dir.canonicalFile) return null
        FileOutputStream(outFile).use { outs ->
          var zeroReads = 0
          while (true) {
            val n = ins.read(buffer)
            if (n < 0) break
            if (n == 0) {
              if (++zeroReads > 16) return null
              continue
            }
            zeroReads = 0
            if (written + n > maxAllowedBytes) {
              return null
            }
            outs.write(buffer, 0, n)
            written += n
          }
          outs.flush()
        }
      }
      succeeded = true
      return SharedItem(mime = mime, name = displayName, size = written, path = stagedName)
    } catch (_: IOException) {
      return null
    } catch (_: SecurityException) {
      return null
    } catch (_: RuntimeException) {
      return null
    } finally {
      if (!succeeded) {
        outFile.delete()
        usedNames.remove(stagedName.lowercase(Locale.ROOT))
      }
    }
  }

  private fun ensureRootDir() {
    if (Files.isSymbolicLink(rootDir.toPath())) {
      throw ShareStoreException("io_error", "Refusing symlinked share staging root.")
    }
    if (!rootDir.exists() && !rootDir.mkdirs() && !rootDir.isDirectory) {
      throw ShareStoreException("io_error", "Failed to create share staging root.")
    }
  }

  private fun resolveConfinedShareDir(id: String): File? {
    if (!rootDir.exists() || Files.isSymbolicLink(rootDir.toPath())) return null
    val dir = File(rootDir, id)
    if (Files.isSymbolicLink(dir.toPath()) ||
      !Files.isDirectory(dir.toPath(), LinkOption.NOFOLLOW_LINKS)
    ) {
      return null
    }
    return try {
      if (dir.canonicalFile.parentFile == rootDir.canonicalFile) dir else null
    } catch (_: IOException) {
      null
    }
  }

  private data class ShareManifest(val id: String, val createdAtMs: Long, val items: List<SharedItem>)

  private fun writeManifest(dir: File, id: String, createdAtMs: Long, items: List<SharedItem>) {
    val payload =
      JsonValue.Obj(
        linkedMapOf(
          "v" to JsonValue.IntVal(1L),
          "id" to JsonValue.Str(id),
          "createdAtMs" to JsonValue.IntVal(createdAtMs),
          "items" to JsonValue.Arr(items.map { it.toJson() }),
        )
      )
    val file = File(dir, NativeIntakeConstants.MANIFEST_FILE_NAME)
    file.writeText(StrictJson.encode(payload), Charsets.UTF_8)
  }

  private fun readManifest(dir: File, expectedId: String?): ShareManifest? {
    val file = File(dir, NativeIntakeConstants.MANIFEST_FILE_NAME)
    if (Files.isSymbolicLink(file.toPath()) ||
      !Files.isRegularFile(file.toPath(), LinkOption.NOFOLLOW_LINKS)
    ) {
      return null
    }
    if (file.length() > NativeIntakeConstants.MAX_ENVELOPE_BYTES) return null
    return try {
      val obj = StrictJson.parse(file.readText(Charsets.UTF_8)) as? JsonValue.Obj ?: return null
      if ((obj["v"] as? JsonValue.IntVal)?.value != 1L) return null
      val id = (obj["id"] as? JsonValue.Str)?.value ?: return null
      if (!IntentRouter.isValidShareId(id)) return null
      if (expectedId != null && id != expectedId) return null
      val createdAtMs = (obj["createdAtMs"] as? JsonValue.IntVal)?.value ?: return null
      val rawItems = (obj["items"] as? JsonValue.Arr)?.items ?: return null
      if (rawItems.size > maxItems) return null
      val items = rawItems.map { SharedItem.fromJson(it) ?: return null }
      ShareManifest(id = id, createdAtMs = createdAtMs, items = items)
    } catch (_: IOException) {
      null
    } catch (_: JsonParseException) {
      null
    }
  }

  private fun readManifestTimestamp(dir: File): Long? {
    if (!Files.isDirectory(dir.toPath(), LinkOption.NOFOLLOW_LINKS)) return null
    return readManifest(dir, expectedId = null)?.createdAtMs
  }

  private fun deleteTreeNoFollow(target: File): Boolean {
    val path = target.toPath()
    if (!Files.exists(path, LinkOption.NOFOLLOW_LINKS)) return false
    if (Files.isDirectory(path, LinkOption.NOFOLLOW_LINKS)) {
      target.listFiles()?.forEach { child -> deleteTreeNoFollow(child) }
    }
    return try {
      Files.deleteIfExists(path)
    } catch (_: IOException) {
      false
    }
  }
}
