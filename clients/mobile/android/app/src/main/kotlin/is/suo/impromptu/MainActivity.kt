package `is`.suo.impromptu

import android.Manifest
import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.os.Bundle
import android.view.Gravity
import android.view.ViewGroup
import android.webkit.PermissionRequest
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.core.net.toUri
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.WebViewAssetLoader
import java.io.ByteArrayInputStream
import java.io.IOException
import java.util.Locale

/**
 * Minimal zero-npm Android Zone A host serving bundled `clients/mobile/www/` assets on
 * `https://appassets.androidplatform.net` and routing app shortcuts, share-sheet intents, and
 * runtime microphone permissions through [ImpNativeIntake].
 */
class MainActivity : ComponentActivity() {
  private lateinit var intake: ImpNativeIntake
  private var webView: WebView? = null

  private val pendingWebMicRequests = ArrayList<PermissionRequest>()
  private val pendingBridgeMicCallbacks = ArrayList<(MicPermissionPolicy.Status) -> Unit>()
  private var micRequestInFlight = false

  private val micPermissionHost =
    object : MicrophonePermissionHost {
      override fun checkMicrophonePermission(): MicPermissionPolicy.Status =
        this@MainActivity.checkMicrophonePermission()

      override fun requestMicrophonePermission(onResult: (MicPermissionPolicy.Status) -> Unit) {
        this@MainActivity.requestMicrophonePermission(onResult)
      }
    }

  private val backPressedCallback =
    object : OnBackPressedCallback(false) {
      override fun handleOnBackPressed() {
        webView?.goBack()
      }
    }

  private val requestMicPermissionLauncher =
    registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
      onMicrophonePermissionResult(granted)
    }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)

    intake = ImpNativeIntake.getInstance(this)
    if (savedInstanceState != null) {
      intake.restoreUndelivered(
        savedInstanceState.getStringArrayList(NativeIntakeConstants.STATE_PENDING_ACTIONS)
      )
    }

    val container =
      FrameLayout(this).apply {
        setBackgroundColor(ContextCompat.getColor(this@MainActivity, R.color.launch_background))
      }
    ViewCompat.setOnApplyWindowInsetsListener(container) { view, insets ->
      val bars =
        insets.getInsets(
          WindowInsetsCompat.Type.systemBars() or
            WindowInsetsCompat.Type.displayCutout() or
            WindowInsetsCompat.Type.ime()
        )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }
    setContentView(container)

    val createdWebView = createZoneAWebView()
    if (createdWebView == null) {
      showWebViewUnavailable(container)
      return
    }
    webView = createdWebView
    container.addView(
      createdWebView,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT,
      ),
    )

    intake.attach(createdWebView, micPermissionHost)
    intake.handleIntent(
      intent = intent,
      isColdStart = true,
      hasSavedInstanceState = savedInstanceState != null,
    )

    onBackPressedDispatcher.addCallback(this, backPressedCallback)

    createdWebView.loadUrl(NativeIntakeConstants.ZONE_A_ENTRY_URL)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    if (::intake.isInitialized && webView != null) {
      intake.handleIntent(
        intent = intent,
        isColdStart = false,
        hasSavedInstanceState = false,
      )
    }
  }

  override fun onSaveInstanceState(outState: Bundle) {
    super.onSaveInstanceState(outState)
    if (::intake.isInitialized) {
      val snapshot = intake.snapshotUndelivered()
      if (snapshot.isNotEmpty()) {
        outState.putStringArrayList(NativeIntakeConstants.STATE_PENDING_ACTIONS, snapshot)
      }
    }
  }

  override fun onResume() {
    super.onResume()
    webView?.onResume()
  }

  override fun onPause() {
    webView?.onPause()
    super.onPause()
  }

  override fun onDestroy() {
    backPressedCallback.isEnabled = false
    flushPendingMicRequests(granted = false)
    val wv = webView
    webView = null
    if (wv != null) {
      if (::intake.isInitialized) {
        intake.detach(wv)
      }
      (wv.parent as? ViewGroup)?.removeView(wv)
      wv.stopLoading()
      wv.destroy()
    }
    super.onDestroy()
  }

  private fun checkMicrophonePermission(): MicPermissionPolicy.Status {
    val hasPerm = hasRecordAudioPermission()
    val prefs = getSharedPreferences(NativeIntakeConstants.PREFS_NAME, MODE_PRIVATE)
    val requestedBefore = prefs.getBoolean(NativeIntakeConstants.PREF_MIC_REQUESTED, false)
    val showRationale =
      ActivityCompat.shouldShowRequestPermissionRationale(this, Manifest.permission.RECORD_AUDIO)
    return MicPermissionPolicy.classifyStatus(hasPerm, requestedBefore, showRationale)
  }

  private fun requestMicrophonePermission(onResult: (MicPermissionPolicy.Status) -> Unit) {
    if (isFinishing || isDestroyed) {
      onResult(MicPermissionPolicy.Status.DENIED)
      return
    }
    if (hasRecordAudioPermission()) {
      onResult(MicPermissionPolicy.Status.GRANTED)
      return
    }
    pendingBridgeMicCallbacks.add(onResult)
    launchMicPermissionPromptIfNeeded()
  }

  private fun hasRecordAudioPermission(): Boolean =
    ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
      PackageManager.PERMISSION_GRANTED

  private fun launchMicPermissionPromptIfNeeded() {
    if (micRequestInFlight) return
    micRequestInFlight = true
    try {
      requestMicPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
    } catch (_: RuntimeException) {
      flushPendingMicRequests(granted = false)
    }
  }

  private fun onMicrophonePermissionResult(granted: Boolean) {
    getSharedPreferences(NativeIntakeConstants.PREFS_NAME, MODE_PRIVATE).edit {
      putBoolean(NativeIntakeConstants.PREF_MIC_REQUESTED, true)
    }
    flushPendingMicRequests(granted = granted)
  }

  private fun flushPendingMicRequests(granted: Boolean) {
    micRequestInFlight = false
    val webRequests = ArrayList(pendingWebMicRequests)
    pendingWebMicRequests.clear()
    val currentUrl = webView?.url
    for (req in webRequests) {
      try {
        val grantable =
          if (granted && !isDestroyed) {
            MicPermissionPolicy.filterGrantableResources(
              req.origin?.toString(),
              currentUrl,
              req.resources,
            )
          } else {
            emptyArray()
          }
        if (grantable.isNotEmpty()) {
          req.grant(grantable)
        } else {
          req.deny()
        }
      } catch (_: IllegalStateException) {
        // Request was already canceled or resolved by the WebView.
      }
    }

    val callbacks = ArrayList(pendingBridgeMicCallbacks)
    pendingBridgeMicCallbacks.clear()
    val status =
      if (granted) MicPermissionPolicy.Status.GRANTED else MicPermissionPolicy.Status.DENIED
    for (cb in callbacks) {
      cb(status)
    }
  }

  private fun handleWebPermissionRequest(request: PermissionRequest) {
    val wv = webView
    if (wv == null || isFinishing || isDestroyed) {
      safeDeny(request)
      return
    }
    val grantable =
      MicPermissionPolicy.filterGrantableResources(
        requestOrigin = request.origin?.toString(),
        currentWebViewUrl = wv.url,
        requestedResources = request.resources,
      )
    if (grantable.isEmpty()) {
      safeDeny(request)
      return
    }
    if (hasRecordAudioPermission()) {
      try {
        request.grant(grantable)
      } catch (_: IllegalStateException) {
        // Already canceled.
      }
      return
    }
    pendingWebMicRequests.add(request)
    launchMicPermissionPromptIfNeeded()
  }

  private fun safeDeny(request: PermissionRequest) {
    try {
      request.deny()
    } catch (_: IllegalStateException) {
      // Already canceled.
    }
  }

  @SuppressLint("SetJavaScriptEnabled") // Required for the trusted bundled Zone A ES-module shell.
  private fun createZoneAWebView(): WebView? {
    val wv =
      try {
        WebView(this)
      } catch (_: RuntimeException) {
        return null
      }

    WebView.setWebContentsDebuggingEnabled(false)
    wv.setBackgroundColor(ContextCompat.getColor(this, R.color.launch_background))
    wv.settings.apply {
      javaScriptEnabled = true
      domStorageEnabled = true
      allowFileAccess = false
      allowContentAccess = false
      mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
      setSupportMultipleWindows(false)
      javaScriptCanOpenWindowsAutomatically = false
      setGeolocationEnabled(false)
      safeBrowsingEnabled = true
      // Allows Start Recording shortcut flows to initialize audio capture feedback immediately;
      // microphone access remains gated by RECORD_AUDIO and WebChromeClient.onPermissionRequest.
      mediaPlaybackRequiresUserGesture = false
    }

    val assetLoader = buildZoneAAssetLoader()
    wv.webViewClient =
      object : WebViewClient() {
        override fun shouldInterceptRequest(
          view: WebView,
          request: WebResourceRequest,
        ): WebResourceResponse? {
          val url = request.url ?: return null
          if (!url.host.equals(NativeIntakeConstants.ZONE_A_HOST, ignoreCase = true)) {
            return null
          }
          if (!url.scheme.equals(NativeIntakeConstants.ZONE_A_SCHEME, ignoreCase = true) ||
            (url.port != -1 && url.port != 443) ||
            url.encodedUserInfo != null
          ) {
            return statusResponse(403, "Forbidden", "Forbidden", includeBody = true)
          }
          val method = request.method?.uppercase(Locale.ROOT) ?: "GET"
          if (method != "GET" && method != "HEAD") {
            return statusResponse(
              405,
              "Method Not Allowed",
              "Method Not Allowed",
              includeBody = true,
            )
          }
          val includeBody = method == "GET"
          val resolved = ZoneAAssetPath.resolve(url.path)
            ?: return statusResponse(403, "Forbidden", "Forbidden", includeBody)
          val response = assetLoader.shouldInterceptRequest(url)
            ?: return statusResponse(404, "Not Found", "Not Found", includeBody)
          if (!includeBody) {
            try {
              response.data?.close()
            } catch (_: IOException) {
              // Ignore close error on discarded HEAD body stream.
            }
            return WebResourceResponse(
              response.mimeType ?: ZoneAAssetPath.mimeTypeFor(resolved),
              response.encoding,
              200,
              "OK",
              ASSET_HEADERS,
              ByteArrayInputStream(ByteArray(0)),
            )
          }
          return response
        }

        override fun shouldOverrideUrlLoading(
          view: WebView,
          request: WebResourceRequest,
        ): Boolean {
          val rawUrl = request.url?.toString() ?: return true
          if (FrameGuard.isAllowedZoneAUrl(rawUrl)) {
            return false
          }
          if (request.isForMainFrame && request.hasGesture()) {
            val safeExternal = IntentRouter.validateExternalHttpUrl(rawUrl)
            if (safeExternal != null) {
              openExternalUrl(safeExternal)
            }
          }
          return true
        }

        override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
          super.onPageStarted(view, url, favicon)
          intake.onPageStarted(view)
        }

        override fun onPageFinished(view: WebView, url: String?) {
          super.onPageFinished(view, url)
          backPressedCallback.isEnabled = view.canGoBack()
          intake.onPageFinished(view, url)
        }

        override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
          super.doUpdateVisitedHistory(view, url, isReload)
          backPressedCallback.isEnabled = view.canGoBack()
        }
      }

    wv.webChromeClient =
      object : WebChromeClient() {
        override fun onPermissionRequest(request: PermissionRequest) {
          runOnUiThread { handleWebPermissionRequest(request) }
        }

        override fun onPermissionRequestCanceled(request: PermissionRequest) {
          runOnUiThread { pendingWebMicRequests.remove(request) }
        }
      }

    return wv
  }

  private fun buildZoneAAssetLoader(): WebViewAssetLoader {
    val assetsHandler = WebViewAssetLoader.AssetsPathHandler(applicationContext)
    return WebViewAssetLoader.Builder()
      .setDomain(NativeIntakeConstants.ZONE_A_HOST)
      .setHttpAllowed(false)
      .addPathHandler("/") { path ->
        val assetPath = ZoneAAssetPath.resolve(path) ?: return@addPathHandler null
        // AssetsPathHandler returns a WebResourceResponse with null data when an asset is missing.
        val data = assetsHandler.handle(assetPath)?.data ?: return@addPathHandler null
        val mime = ZoneAAssetPath.mimeTypeFor(assetPath)
        val encoding = if (mime.startsWith("text/") || mime == "application/json") "utf-8" else null
        WebResourceResponse(mime, encoding, 200, "OK", ASSET_HEADERS, data)
      }
      .build()
  }

  private fun statusResponse(
    code: Int,
    reason: String,
    body: String,
    includeBody: Boolean,
  ): WebResourceResponse {
    val bytes = if (includeBody) body.toByteArray(Charsets.UTF_8) else ByteArray(0)
    return WebResourceResponse(
      "text/plain",
      "utf-8",
      code,
      reason,
      ASSET_HEADERS,
      ByteArrayInputStream(bytes),
    )
  }

  private fun openExternalUrl(url: String) {
    val viewIntent =
      Intent(Intent.ACTION_VIEW, url.toUri()).apply {
        addCategory(Intent.CATEGORY_BROWSABLE)
      }
    try {
      startActivity(viewIntent)
    } catch (_: ActivityNotFoundException) {
      // No browser installed to handle the external link.
    }
  }

  private fun showWebViewUnavailable(container: FrameLayout) {
    val paddingPx = (24 * resources.displayMetrics.density).toInt()
    val message =
      TextView(this).apply {
        setText(R.string.webview_unavailable_message)
        setTextColor(ContextCompat.getColor(this@MainActivity, R.color.launch_foreground))
        gravity = Gravity.CENTER
        setPadding(paddingPx, paddingPx, paddingPx, paddingPx)
      }
    container.addView(
      message,
      FrameLayout.LayoutParams(
        ViewGroup.LayoutParams.MATCH_PARENT,
        ViewGroup.LayoutParams.MATCH_PARENT,
      ),
    )
  }

  companion object {
    private val ASSET_HEADERS =
      mapOf(
        "Cache-Control" to "no-store",
        "X-Content-Type-Options" to "nosniff",
        "Referrer-Policy" to "no-referrer",
        "Cross-Origin-Resource-Policy" to "same-origin",
      )
  }
}
