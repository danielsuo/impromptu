package `is`.suo.impromptu

import java.io.File
import javax.xml.parsers.DocumentBuilderFactory
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element

class AndroidResourcesContractTest {
  private val mainDir: File =
    listOf(File("src/main"), File("app/src/main")).first { it.isDirectory }

  private fun parseXml(relPath: String): Element {
    val factory = DocumentBuilderFactory.newInstance().apply { isNamespaceAware = false }
    return factory.newDocumentBuilder().parse(File(mainDir, relPath)).documentElement
  }

  private fun Element.children(tag: String): List<Element> {
    val out = ArrayList<Element>()
    val nodes = childNodes
    for (i in 0 until nodes.length) {
      val node = nodes.item(i)
      if (node is Element && node.tagName == tag) out.add(node)
    }
    return out
  }

  @Test
  fun manifestDeclaresPermissionsSingleTaskShortcutsAndShareFilters() {
    val manifest = parseXml("AndroidManifest.xml")
    val perms = manifest.children("uses-permission").map { it.getAttribute("android:name") }.toSet()
    assertTrue("android.permission.RECORD_AUDIO" in perms)
    assertTrue("android.permission.INTERNET" in perms)

    val micFeature =
      manifest.children("uses-feature").single {
        it.getAttribute("android:name") == "android.hardware.microphone"
      }
    assertEquals("false", micFeature.getAttribute("android:required"))

    val app = manifest.children("application").single()
    assertEquals("false", app.getAttribute("android:allowBackup"))
    assertEquals("false", app.getAttribute("android:usesCleartextTraffic"))
    assertEquals("@xml/network_security_config", app.getAttribute("android:networkSecurityConfig"))

    val activity = app.children("activity").single()
    assertEquals(".MainActivity", activity.getAttribute("android:name"))
    assertEquals("true", activity.getAttribute("android:exported"))
    assertEquals("singleTask", activity.getAttribute("android:launchMode"))

    val meta =
      activity.children("meta-data").single {
        it.getAttribute("android:name") == "android.app.shortcuts"
      }
    assertEquals("@xml/shortcuts", meta.getAttribute("android:resource"))

    val filters = activity.children("intent-filter")
    val viewFilter =
      filters.single { f ->
        f.children("action").any { it.getAttribute("android:name") == "android.intent.action.VIEW" }
      }
    val viewData = viewFilter.children("data").single()
    assertEquals("impromptu", viewData.getAttribute("android:scheme"))
    assertEquals("action", viewData.getAttribute("android:host"))

    val expectedMimes = setOf("text/*", "image/*", "audio/*", "application/pdf", "*/*")
    for (action in listOf("android.intent.action.SEND", "android.intent.action.SEND_MULTIPLE")) {
      val filter =
        filters.single { f ->
          f.children("action").any { it.getAttribute("android:name") == action }
        }
      assertTrue(
        filter.children("category").any {
          it.getAttribute("android:name") == "android.intent.category.DEFAULT"
        }
      )
      val mimes = filter.children("data").map { it.getAttribute("android:mimeType") }.toSet()
      assertEquals("MIME set for $action", expectedMimes, mimes)
    }
  }

  @Test
  fun shortcutsXmlMatchesStringsDrawablesAndCanonicalActions() {
    val strings =
      parseXml("res/values/strings.xml")
        .children("string")
        .associate { it.getAttribute("name") to it.textContent }
    val shortcuts = parseXml("res/xml/shortcuts.xml").children("shortcut")
    val expected =
      listOf(
        Triple("shortcut_record", "impromptu://action/record", "Start Recording"),
        Triple("shortcut_capture", "impromptu://action/capture", "Quick Capture"),
        Triple("shortcut_search", "impromptu://action/search", "Search"),
      )
    assertEquals(expected.size, shortcuts.size)

    shortcuts.zip(expected).forEach { (el, spec) ->
      val (id, uri, longLabel) = spec
      assertEquals(id, el.getAttribute("android:shortcutId"))
      assertEquals("true", el.getAttribute("android:enabled"))

      val iconRef = el.getAttribute("android:icon")
      assertTrue(iconRef.startsWith("@drawable/"))
      assertTrue(File(mainDir, "res/drawable/${iconRef.removePrefix("@drawable/")}.xml").isFile)

      val shortKey = el.getAttribute("android:shortcutShortLabel").removePrefix("@string/")
      val longKey = el.getAttribute("android:shortcutLongLabel").removePrefix("@string/")
      val disabledKey = el.getAttribute("android:shortcutDisabledMessage").removePrefix("@string/")
      assertTrue(requireNotNull(strings[shortKey]).isNotBlank())
      assertEquals(longLabel, strings[longKey])
      assertTrue(requireNotNull(strings[disabledKey]).isNotBlank())

      val intent = el.children("intent").single()
      assertEquals("android.intent.action.VIEW", intent.getAttribute("android:action"))
      assertEquals("is.suo.impromptu", intent.getAttribute("android:targetPackage"))
      assertEquals("is.suo.impromptu.MainActivity", intent.getAttribute("android:targetClass"))
      assertEquals(uri, intent.getAttribute("android:data"))
    }
  }

  @Test
  fun mainSourcesNeverUseJavascriptInterface() {
    val forbiddenAnnotation = "@" + "JavascriptInterface"
    val forbiddenCall = "addJavascriptInterface"
    File(mainDir, "kotlin")
      .walkTopDown()
      .filter { it.isFile && it.extension == "kt" }
      .forEach { file ->
        val text = file.readText(Charsets.UTF_8)
        assertFalse("${file.name} must not use $forbiddenAnnotation", text.contains(forbiddenAnnotation))
        assertFalse("${file.name} must not call $forbiddenCall", text.contains(forbiddenCall))
      }
  }
}
