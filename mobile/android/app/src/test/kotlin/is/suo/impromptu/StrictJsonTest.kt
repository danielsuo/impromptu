package `is`.suo.impromptu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class StrictJsonTest {
  @Test
  fun parsesAndRoundTripsPrimitivesAndSurrogatePairs() {
    val raw = """{"v":1,"ok":true,"n":null,"f":1.5,"s":"hi\n\uD83C\uDF99","a":[0,-42]}"""
    val parsed = StrictJson.parse(raw) as JsonValue.Obj
    assertEquals(JsonValue.IntVal(1L), parsed["v"])
    assertEquals(JsonValue.Bool(true), parsed["ok"])
    assertEquals(JsonValue.Null, parsed["n"])
    assertEquals(JsonValue.FloatVal(1.5), parsed["f"])
    assertEquals(JsonValue.Str("hi\n\uD83C\uDF99"), parsed["s"])
    assertEquals(parsed, StrictJson.parse(StrictJson.encode(parsed)))
  }

  @Test
  fun rejectsForbiddenPrototypeKeysAndDuplicates() {
    for (key in listOf("__proto__", "constructor", "prototype")) {
      assertThrows(JsonParseException::class.java) {
        StrictJson.parse("""{"$key":{}}""")
      }
      assertThrows(JsonParseException::class.java) {
        StrictJson.parse("""{"args":{"$key":1}}""")
      }
    }
    assertThrows(JsonParseException::class.java) {
      StrictJson.parse("""{"\u005f_proto__":1}""")
    }
    assertThrows(JsonParseException::class.java) {
      StrictJson.parse("""{"a":1,"a":2}""")
    }
  }

  @Test
  fun enforcesDepthAndUtf8ByteBounds() {
    val depth16 = "[".repeat(16) + "]".repeat(16)
    StrictJson.parse(depth16)
    val depth17 = "[".repeat(17) + "]".repeat(17)
    assertThrows(JsonParseException::class.java) { StrictJson.parse(depth17) }

    val exact = "\"" + "a".repeat(NativeIntakeConstants.MAX_ENVELOPE_BYTES - 2) + "\""
    StrictJson.parse(exact)
    val over = "\"" + "a".repeat(NativeIntakeConstants.MAX_ENVELOPE_BYTES - 1) + "\""
    assertThrows(JsonParseException::class.java) { StrictJson.parse(over) }

    // Multibyte UTF-8 exceeds maxBytes even when char length is smaller.
    assertThrows(JsonParseException::class.java) {
      StrictJson.parse("\"ééé\"", maxBytes = 6)
    }
  }

  @Test
  fun rejectsMalformedJsonAndLoneSurrogates() {
    val badInputs =
      listOf(
        "",
        "   ",
        "{} trailing",
        "{\"a\":1,}",
        "[1,]",
        "01",
        "1.",
        "1e",
        "\"\\uD800\"",
        "\"\\uDC00\"",
        "\"\\uD800x\"",
        "\"\\x\"",
        "\"raw\nnewline\"",
        "1e999",
      )
    for (bad in badInputs) {
      assertThrows("expected failure for: $bad", JsonParseException::class.java) {
        StrictJson.parse(bad)
      }
    }
  }

  @Test
  fun encodeForJsEscapesScriptBreakoutAndLineSeparators() {
    val encoded =
      StrictJson.encode(
        JsonValue.Str("</script><img\u2028\u2029\uD800"),
        escapeForJs = true,
      )
    assertFalse(encoded.contains("<"))
    assertFalse(encoded.contains(">"))
    assertFalse(encoded.contains("\u2028"))
    assertFalse(encoded.contains("\u2029"))
    assertTrue(encoded.contains("\\u003c/script\\u003e"))
    assertTrue(encoded.contains("\\u2028\\u2029"))
    assertTrue(encoded.contains("\uFFFD"))
  }
}
