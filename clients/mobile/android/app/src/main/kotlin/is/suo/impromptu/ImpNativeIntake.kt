package `is`.suo.impromptu

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.util.Log
import android.webkit.WebView
import androidx.annotation.MainThread
import androidx.core.content.IntentCompat
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.ScriptHandler
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.IOException
import java.lang.ref.WeakReference
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/** Host callback supplied by [MainActivity] for runtime `RECORD_AUDIO` permission queries. */
internal interface MicrophonePermissionHost {
  @MainThread
  fun checkMicrophonePermission(): MicPermissionPolicy.Status

  @MainThread
  fun requestMicrophonePermission(onResult: (MicPermissionPolicy.Status) -> Unit)
}

/**
 * Process-scoped Android adapter connecting incoming shortcut/share intents, [ShareStagingStore],
 * and [NativeActionQueue] to the active Zone A [WebView] via origin-bound
 * [WebViewCompat.addWebMessageListener].
 */
internal class ImpNativeIntake private constructor(
  private val appContext: Context,
) {
  private val store = ShareStagingStore(appContext.cacheDir)
  private val queue = NativeActionQueue()
  private val rateLimiter = TokenBucketRateLimiter()
  private val mainHandler = Handler(Looper.getMainLooper())
  private val ioExecutor: ExecutorService =
    Executors.newSingleThreadExecutor { runnable ->
      Thread(runnable, "imp-native-intake-io").apply { isDaemon = true }
    }

  private var attachedWebViewRef: WeakReference<WebView>? = null
  private var micHostRef: WeakReference<MicrophonePermissionHost>? = null
  private var scriptHandler: ScriptHandler? = null
  private var hasWebMessageListener = false
  private var hasDocumentStartScript = false

  private val attachedWebView: WebView?
    get() = attachedWebViewRef?.get()

  private val micHost: MicrophonePermissionHost?
    get() = micHostRef?.get()

  private val messageListener =
    WebViewCompat.WebMessageListener { view, message, sourceOrigin, isMainFrame, replyProxy ->
      handleWebMessage(view, message, sourceOrigin, isMainFrame, replyProxy)
    }

  @MainThread
  fun attach(webView: WebView, host: MicrophonePermissionHost) {
    if (attachedWebView === webView) {
      micHostRef = WeakReference(host)
      return
    }
    attachedWebView?.let { detach(it) }
    attachedWebViewRef = WeakReference(webView)
    micHostRef = WeakReference(host)
    queue.markNotReady()

    val allowedOrigins = setOf(NativeIntakeConstants.ZONE_A_ORIGIN)
    if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
      WebViewCompat.addWebMessageListener(
        webView,
        NativeIntakeConstants.BRIDGE_LISTENER_NAME,
        allowedOrigins,
        messageListener,
      )
      hasWebMessageListener = true
    } else {
      hasWebMessageListener = false
      Log.w(TAG, "WEB_MESSAGE_LISTENER unsupported; ImpNativeIntake RPC bridge disabled.")
    }

    if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
      scriptHandler =
        WebViewCompat.addDocumentStartJavaScript(
          webView,
          NativeActionQueue.BOOTSTRAP_SCRIPT,
          allowedOrigins,
        )
      hasDocumentStartScript = true
    } else {
      scriptHandler = null
      hasDocumentStartScript = false
    }

    ioExecutor.execute {
      try {
        store.sweepExpired()
      } catch (e: RuntimeException) {
        Log.w(TAG, "Failed to sweep expired staged shares.", e)
      }
    }
  }

  @MainThread
  fun detach(webView: WebView) {
    if (attachedWebView !== webView) return
    queue.markNotReady()
    if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
      scriptHandler?.remove()
    }
    scriptHandler = null
    hasDocumentStartScript = false
    if (hasWebMessageListener &&
      WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)
    ) {
      WebViewCompat.removeWebMessageListener(webView, NativeIntakeConstants.BRIDGE_LISTENER_NAME)
    }
    hasWebMessageListener = false
    attachedWebViewRef = null
    micHostRef = null
  }

  @MainThread
  fun onPageStarted(webView: WebView) {
    if (attachedWebView === webView) {
      queue.markNotReady()
    }
  }

  @MainThread
  fun onPageFinished(webView: WebView, url: String?) {
    if (attachedWebView !== webView) return
    if (!FrameGuard.isAllowedZoneAUrl(url) || !FrameGuard.isAllowedZoneAUrl(webView.url)) {
      queue.markNotReady()
      return
    }
    if (!hasDocumentStartScript && hasWebMessageListener) {
      webView.evaluateJavascript(NativeActionQueue.BOOTSTRAP_SCRIPT, null)
    }
    markReadyAndFlush(webView)
  }

  @MainThread
  fun snapshotUndelivered(): ArrayList<String> = queue.snapshotUndeliveredJson()

  @MainThread
  fun restoreUndelivered(serialized: List<String>?) {
    val evicted = queue.restoreUndeliveredJson(serialized)
    scheduleClearShares(evicted)
  }

  /**
   * Consumes a cold-start (`onCreate`) or warm-resume (`onNewIntent`) intent at most once.
   * Returns true when a shortcut or share intent was accepted for dispatch or staging.
   */
  @MainThread
  fun handleIntent(
    intent: Intent?,
    isColdStart: Boolean,
    hasSavedInstanceState: Boolean,
  ): Boolean {
    if (intent == null) return false
    val alreadyConsumed =
      try {
        intent.getBooleanExtra(NativeIntakeConstants.EXTRA_INTENT_CONSUMED, false)
      } catch (_: RuntimeException) {
        false
      }
    val launchedFromHistory = (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
    if (!IntentRouter.shouldConsumeIntent(
        isColdStart = isColdStart,
        hasSavedInstanceState = hasSavedInstanceState,
        alreadyConsumed = alreadyConsumed,
        launchedFromHistory = launchedFromHistory,
      )
    ) {
      return false
    }

    val shortcutId = safeGetStringExtra(intent, Intent.EXTRA_SHORTCUT_ID)
    val shortcut = IntentRouter.parseShortcutIntent(intent.action, intent.dataString, shortcutId)
    if (shortcut != null) {
      markIntentConsumed(intent)
      enqueueAndMaybeDeliver(NativeAction.Shortcut(shortcut))
      return true
    }

    if (!IntentRouter.isShareAction(intent.action)) return false
    markIntentConsumed(intent)

    val rawText = extractShareText(intent)
    val rawSubject = safeGetCharSequenceExtra(intent, Intent.EXTRA_SUBJECT)
    val rawTitle = safeGetCharSequenceExtra(intent, Intent.EXTRA_TITLE)
    val intentMime = intent.type
    val streamUris = extractAllowedStreamUris(intent)

    ioExecutor.execute {
      stageAndEnqueue(rawText, rawSubject, rawTitle, intentMime, streamUris)
    }
    return true
  }

  private fun stageAndEnqueue(
    rawText: String?,
    rawSubject: String?,
    rawTitle: String?,
    intentMime: String?,
    streamUris: List<Uri>,
  ) {
    val parsedText = IntentRouter.parseShareText(rawText, rawSubject, rawTitle)
    val resolver = appContext.contentResolver
    val streams =
      streamUris.map { uri ->
        IncomingShareStream(
          displayName = queryDisplayName(resolver, uri),
          resolvedMime = safeGetType(resolver, uri),
          intentMime = intentMime,
          open = { resolver.openInputStream(uri) },
        )
      }
    val result =
      try {
        store.stageShare(parsedText, streams)
      } catch (e: ShareStoreException) {
        Log.w(TAG, "Share staging rejected (${e.code}).")
        return
      } catch (e: IOException) {
        Log.w(TAG, "Share staging I/O failure.", e)
        return
      }
    if (result.skippedItems > 0) {
      Log.i(TAG, "Skipped ${result.skippedItems} share attachment(s) due to caps or read errors.")
    }
    val action = result.action ?: return
    mainHandler.post { enqueueAndMaybeDeliver(action) }
  }

  @MainThread
  private fun enqueueAndMaybeDeliver(action: NativeAction) {
    val outcome = queue.enqueue(action)
    scheduleClearShares(outcome.evictedShareIds)
    val immediate = outcome.deliverNow ?: return
    val webView = attachedWebView
    if (webView == null || !FrameGuard.isAllowedZoneAUrl(webView.url)) {
      queue.requeueUndelivered(listOf(immediate))
      return
    }
    webView.evaluateJavascript(NativeActionQueue.buildDispatchScript(immediate), null)
  }

  @MainThread
  private fun markReadyAndFlush(webView: WebView) {
    if (attachedWebView !== webView || !FrameGuard.isAllowedZoneAUrl(webView.url)) {
      queue.markNotReady()
      return
    }
    val actions = queue.markReadyAndDrain()
    for (action in actions) {
      webView.evaluateJavascript(NativeActionQueue.buildDispatchScript(action), null)
    }
  }

  @MainThread
  private fun handleWebMessage(
    view: WebView,
    message: WebMessageCompat,
    sourceOrigin: Uri,
    isMainFrame: Boolean,
    replyProxy: JavaScriptReplyProxy,
  ) {
    if (view !== attachedWebView) return
    if (!FrameGuard.isAuthorized(isMainFrame, sourceOrigin.toString(), view.url)) {
      return
    }
    if (message.type != WebMessageCompat.TYPE_STRING) return
    val raw = message.data
    val parsed = IntakeBridgeProtocol.parseRequest(raw)
    if (!rateLimiter.tryAcquire()) {
      val reqId =
        when (parsed) {
          is ParsedBridgeMessage.Request -> parsed.id
          is ParsedBridgeMessage.Failure -> parsed.id
        }
      if (reqId != null) {
        safePostReply(
          replyProxy,
          IntakeBridgeProtocol.encodeError(reqId, "rate_limited", "Bridge rate limit exceeded."),
        )
      }
      return
    }

    when (parsed) {
      is ParsedBridgeMessage.Failure -> {
        if (parsed.id != null) {
          safePostReply(
            replyProxy,
            IntakeBridgeProtocol.encodeError(parsed.id, parsed.code, parsed.message),
          )
        }
      }
      is ParsedBridgeMessage.Request -> dispatchRequest(view, parsed.id, parsed.op, replyProxy)
    }
  }

  @MainThread
  private fun dispatchRequest(
    view: WebView,
    id: String,
    op: IntakeOp,
    replyProxy: JavaScriptReplyProxy,
  ) {
    when (op) {
      IntakeOp.Ready -> {
        markReadyAndFlush(view)
        safePostReply(
          replyProxy,
          IntakeBridgeProtocol.encodeOk(
            id,
            JsonValue.Obj(linkedMapOf("ok" to JsonValue.Bool(true))),
          ),
        )
      }
      IntakeOp.DrainPending -> {
        val actions = queue.drain()
        safePostReply(
          replyProxy,
          IntakeBridgeProtocol.encodeOk(
            id,
            JsonValue.Obj(
              linkedMapOf("actions" to JsonValue.Arr(actions.map { it.toJson() }))
            ),
          ),
        )
      }
      is IntakeOp.ReadShareItem -> {
        val viewRef = WeakReference(view)
        ioExecutor.execute {
          val reply = IntakeBridgeProtocol.executeReadShareItem(id, op, store)
          postReplyIfAttached(viewRef, replyProxy, reply)
        }
      }
      is IntakeOp.ClearShare -> {
        val viewRef = WeakReference(view)
        ioExecutor.execute {
          val reply = IntakeBridgeProtocol.executeClearShare(id, op, store)
          postReplyIfAttached(viewRef, replyProxy, reply)
        }
      }
      IntakeOp.CheckMicrophonePermission -> {
        val host = micHost
        if (host == null) {
          safePostReply(
            replyProxy,
            IntakeBridgeProtocol.encodeError(id, "bridge_error", "Bridge is closed."),
          )
          return
        }
        val status = host.checkMicrophonePermission()
        safePostReply(replyProxy, encodeStatusReply(id, status))
      }
      IntakeOp.RequestMicrophonePermission -> {
        val host = micHost
        if (host == null) {
          safePostReply(
            replyProxy,
            IntakeBridgeProtocol.encodeError(id, "bridge_error", "Bridge is closed."),
          )
          return
        }
        host.requestMicrophonePermission { status ->
          if (attachedWebView === view && FrameGuard.isAllowedZoneAUrl(view.url)) {
            safePostReply(replyProxy, encodeStatusReply(id, status))
          }
        }
      }
    }
  }

  private fun postReplyIfAttached(
    viewRef: WeakReference<WebView>,
    replyProxy: JavaScriptReplyProxy,
    reply: String,
  ) {
    mainHandler.post {
      val view = viewRef.get() ?: return@post
      if (attachedWebView === view && FrameGuard.isAllowedZoneAUrl(view.url)) {
        safePostReply(replyProxy, reply)
      }
    }
  }

  private fun safePostReply(replyProxy: JavaScriptReplyProxy, reply: String) {
    if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
      replyProxy.postMessage(reply)
    }
  }

  private fun encodeStatusReply(id: String, status: MicPermissionPolicy.Status): String =
    IntakeBridgeProtocol.encodeOk(
      id,
      JsonValue.Obj(linkedMapOf("status" to JsonValue.Str(status.wireName))),
    )

  private fun scheduleClearShares(ids: List<String>) {
    if (ids.isEmpty()) return
    ioExecutor.execute {
      for (id in ids) {
        try {
          store.clearShare(id)
        } catch (_: RuntimeException) {
          // Best-effort cleanup; expired shares are also swept on the 24h TTL.
        }
      }
    }
  }

  private fun extractShareText(intent: Intent): String? {
    safeGetCharSequenceExtra(intent, Intent.EXTRA_TEXT)?.let { return it }
    if (intent.action == NativeIntakeConstants.ACTION_SEND_MULTIPLE) {
      val list =
        try {
          intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT)
        } catch (_: RuntimeException) {
          null
        }
      if (!list.isNullOrEmpty()) {
        return list
          .asSequence()
          .take(NativeIntakeConstants.MAX_SHARE_ITEMS)
          .mapNotNull { it?.toString()?.takeIf(String::isNotBlank) }
          .joinToString("\n")
          .takeIf { it.isNotEmpty() }
      }
    }
    return null
  }

  private fun extractAllowedStreamUris(intent: Intent): List<Uri> {
    val raw: List<*> =
      try {
        when (intent.action) {
          NativeIntakeConstants.ACTION_SEND ->
            listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
          NativeIntakeConstants.ACTION_SEND_MULTIPLE ->
            IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
              ?: emptyList<Any?>()
          else -> emptyList<Any?>()
        }
      } catch (_: RuntimeException) {
        emptyList<Any?>()
      }
    val ownPkg = appContext.packageName
    return raw
      .asSequence()
      .take(NativeIntakeConstants.MAX_SHARE_ITEMS * 2)
      .filterIsInstance<Uri>()
      .filter { uri -> IntentRouter.isAllowedStreamUri(uri.scheme, uri.authority, ownPkg) }
      .take(NativeIntakeConstants.MAX_SHARE_ITEMS)
      .toList()
  }

  private fun queryDisplayName(resolver: ContentResolver, uri: Uri): String? =
    try {
      resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
        if (!cursor.moveToFirst()) return@use null
        val col = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
        if (col < 0 || cursor.isNull(col)) null else cursor.getString(col)
      }
    } catch (_: SecurityException) {
      null
    } catch (_: RuntimeException) {
      null
    }

  private fun safeGetType(resolver: ContentResolver, uri: Uri): String? =
    try {
      resolver.getType(uri)
    } catch (_: SecurityException) {
      null
    } catch (_: RuntimeException) {
      null
    }

  private fun safeGetStringExtra(intent: Intent, key: String): String? =
    try {
      intent.getStringExtra(key)
    } catch (_: RuntimeException) {
      null
    }

  private fun safeGetCharSequenceExtra(intent: Intent, key: String): String? =
    try {
      intent.getCharSequenceExtra(key)?.toString()
    } catch (_: RuntimeException) {
      null
    }

  private fun markIntentConsumed(intent: Intent) {
    try {
      intent.putExtra(NativeIntakeConstants.EXTRA_INTENT_CONSUMED, true)
    } catch (_: RuntimeException) {
      // Unwritable/corrupt extras bundle; savedInstanceState still prevents cold-start replay.
    }
  }

  companion object {
    private const val TAG = "ImpNativeIntake"

    @Volatile
    private var instance: ImpNativeIntake? = null

    fun getInstance(context: Context): ImpNativeIntake =
      instance
        ?: synchronized(this) {
          instance ?: ImpNativeIntake(context.applicationContext).also { instance = it }
        }
  }
}
