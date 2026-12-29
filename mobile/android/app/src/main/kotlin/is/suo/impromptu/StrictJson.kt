package `is`.suo.impromptu

/** Thrown when JSON input violates RFC 8259, byte/depth limits, or key hygiene rules. */
internal class JsonParseException(message: String) : IllegalArgumentException(message)

/** Minimal immutable JSON AST shared identically by Android runtime and JVM unit tests. */
internal sealed interface JsonValue {
  data object Null : JsonValue

  data class Bool(val value: Boolean) : JsonValue

  data class IntVal(val value: Long) : JsonValue

  data class FloatVal(val value: Double) : JsonValue

  data class Str(val value: String) : JsonValue

  data class Arr(val items: List<JsonValue>) : JsonValue

  data class Obj(val entries: Map<String, JsonValue>) : JsonValue {
    operator fun get(key: String): JsonValue? = entries[key]
  }
}

/**
 * Strict, dependency-free RFC 8259 JSON codec enforcing byte/depth bounds, unique keys, and
 * rejection of prototype-pollution keys before building objects.
 */
internal object StrictJson {
  val FORBIDDEN_KEYS: Set<String> = setOf("__proto__", "constructor", "prototype")

  fun parse(
    raw: String,
    maxBytes: Int = NativeIntakeConstants.MAX_ENVELOPE_BYTES,
    maxDepth: Int = NativeIntakeConstants.MAX_ENVELOPE_DEPTH,
    forbiddenKeys: Set<String> = FORBIDDEN_KEYS,
  ): JsonValue {
    if (raw.length > maxBytes || raw.toByteArray(Charsets.UTF_8).size > maxBytes) {
      throw JsonParseException("JSON exceeds $maxBytes-byte limit.")
    }
    return Parser(raw, maxDepth, forbiddenKeys).parseRoot()
  }

  fun encode(value: JsonValue, escapeForJs: Boolean = false): String {
    val sb = StringBuilder()
    appendValue(sb, value, escapeForJs)
    return sb.toString()
  }

  private fun appendValue(sb: StringBuilder, value: JsonValue, escapeForJs: Boolean) {
    when (value) {
      JsonValue.Null -> sb.append("null")
      is JsonValue.Bool -> sb.append(if (value.value) "true" else "false")
      is JsonValue.IntVal -> sb.append(value.value)
      is JsonValue.FloatVal -> {
        if (!value.value.isFinite()) {
          throw IllegalArgumentException("Cannot encode non-finite JSON number.")
        }
        sb.append(value.value)
      }
      is JsonValue.Str -> appendString(sb, value.value, escapeForJs)
      is JsonValue.Arr -> {
        sb.append('[')
        value.items.forEachIndexed { idx, item ->
          if (idx > 0) sb.append(',')
          appendValue(sb, item, escapeForJs)
        }
        sb.append(']')
      }
      is JsonValue.Obj -> {
        sb.append('{')
        var first = true
        for ((k, v) in value.entries) {
          if (!first) sb.append(',')
          first = false
          appendString(sb, k, escapeForJs)
          sb.append(':')
          appendValue(sb, v, escapeForJs)
        }
        sb.append('}')
      }
    }
  }

  private fun appendString(sb: StringBuilder, s: String, escapeForJs: Boolean) {
    sb.append('"')
    var i = 0
    while (i < s.length) {
      val c = s[i]
      when {
        c == '"' -> sb.append("\\\"")
        c == '\\' -> sb.append("\\\\")
        c == '\b' -> sb.append("\\b")
        c == '\u000C' -> sb.append("\\f")
        c == '\n' -> sb.append("\\n")
        c == '\r' -> sb.append("\\r")
        c == '\t' -> sb.append("\\t")
        c.code < 0x20 -> appendHexEscape(sb, c.code)
        escapeForJs && (c == '<' || c == '>' || c == '\u2028' || c == '\u2029') ->
          appendHexEscape(sb, c.code)
        c.isHighSurrogate() -> {
          if (i + 1 < s.length && s[i + 1].isLowSurrogate()) {
            sb.append(c)
            sb.append(s[i + 1])
            i++
          } else {
            sb.append('\uFFFD')
          }
        }
        c.isLowSurrogate() -> sb.append('\uFFFD')
        else -> sb.append(c)
      }
      i++
    }
    sb.append('"')
  }

  private fun appendHexEscape(sb: StringBuilder, code: Int) {
    val hex = "0123456789abcdef"
    sb.append("\\u")
    sb.append(hex[(code ushr 12) and 0xF])
    sb.append(hex[(code ushr 8) and 0xF])
    sb.append(hex[(code ushr 4) and 0xF])
    sb.append(hex[code and 0xF])
  }

  private class Parser(
    private val src: String,
    private val maxDepth: Int,
    private val forbiddenKeys: Set<String>,
  ) {
    private var pos = 0

    fun parseRoot(): JsonValue {
      skipWs()
      if (pos >= src.length) throw JsonParseException("Empty JSON input.")
      val value = parseValue(depth = 0)
      skipWs()
      if (pos != src.length) throw JsonParseException("Unexpected trailing JSON data.")
      return value
    }

    private fun parseValue(depth: Int): JsonValue {
      skipWs()
      if (pos >= src.length) throw JsonParseException("Unexpected end of JSON input.")
      return when (val c = src[pos]) {
        '{' -> parseObject(depth + 1)
        '[' -> parseArray(depth + 1)
        '"' -> JsonValue.Str(parseString())
        't' -> {
          expectLiteral("true")
          JsonValue.Bool(true)
        }
        'f' -> {
          expectLiteral("false")
          JsonValue.Bool(false)
        }
        'n' -> {
          expectLiteral("null")
          JsonValue.Null
        }
        '-', in '0'..'9' -> parseNumber()
        else -> throw JsonParseException("Unexpected JSON character '$c' at index $pos.")
      }
    }

    private fun parseObject(depth: Int): JsonValue.Obj {
      if (depth > maxDepth) throw JsonParseException("JSON nesting exceeds depth $maxDepth.")
      pos++ // '{'
      skipWs()
      val map = LinkedHashMap<String, JsonValue>()
      if (pos < src.length && src[pos] == '}') {
        pos++
        return JsonValue.Obj(map)
      }
      while (true) {
        skipWs()
        if (pos >= src.length || src[pos] != '"') {
          throw JsonParseException("Expected JSON object key string at index $pos.")
        }
        val key = parseString()
        if (key in forbiddenKeys) {
          throw JsonParseException("Forbidden JSON key '$key'.")
        }
        if (map.containsKey(key)) {
          throw JsonParseException("Duplicate JSON key '$key'.")
        }
        skipWs()
        if (pos >= src.length || src[pos] != ':') {
          throw JsonParseException("Expected ':' after JSON key at index $pos.")
        }
        pos++
        map[key] = parseValue(depth)
        skipWs()
        if (pos >= src.length) throw JsonParseException("Unterminated JSON object.")
        when (src[pos++]) {
          ',' -> continue
          '}' -> return JsonValue.Obj(map)
          else -> throw JsonParseException("Expected ',' or '}' at index ${pos - 1}.")
        }
      }
    }

    private fun parseArray(depth: Int): JsonValue.Arr {
      if (depth > maxDepth) throw JsonParseException("JSON nesting exceeds depth $maxDepth.")
      pos++ // '['
      skipWs()
      val list = ArrayList<JsonValue>()
      if (pos < src.length && src[pos] == ']') {
        pos++
        return JsonValue.Arr(list)
      }
      while (true) {
        list.add(parseValue(depth))
        skipWs()
        if (pos >= src.length) throw JsonParseException("Unterminated JSON array.")
        when (src[pos++]) {
          ',' -> continue
          ']' -> return JsonValue.Arr(list)
          else -> throw JsonParseException("Expected ',' or ']' at index ${pos - 1}.")
        }
      }
    }

    private fun parseString(): String {
      pos++ // '"'
      val sb = StringBuilder()
      while (pos < src.length) {
        val c = src[pos++]
        when {
          c == '"' -> return sb.toString()
          c == '\\' -> {
            if (pos >= src.length) throw JsonParseException("Unterminated JSON escape.")
            when (val esc = src[pos++]) {
              '"' -> sb.append('"')
              '\\' -> sb.append('\\')
              '/' -> sb.append('/')
              'b' -> sb.append('\b')
              'f' -> sb.append('\u000C')
              'n' -> sb.append('\n')
              'r' -> sb.append('\r')
              't' -> sb.append('\t')
              'u' -> {
                val unit = parseHex4().toChar()
                if (unit.isHighSurrogate()) {
                  if (pos + 2 > src.length || src[pos] != '\\' || src[pos + 1] != 'u') {
                    throw JsonParseException("Unpaired high surrogate escape in JSON string.")
                  }
                  pos += 2
                  val low = parseHex4().toChar()
                  if (!low.isLowSurrogate()) {
                    throw JsonParseException("Invalid surrogate pair escape in JSON string.")
                  }
                  sb.append(unit)
                  sb.append(low)
                } else if (unit.isLowSurrogate()) {
                  throw JsonParseException("Unpaired low surrogate escape in JSON string.")
                } else {
                  sb.append(unit)
                }
              }
              else -> throw JsonParseException("Invalid JSON escape '\\$esc'.")
            }
          }
          c.code < 0x20 -> throw JsonParseException("Unescaped control character in JSON string.")
          c.isHighSurrogate() -> {
            if (pos >= src.length || !src[pos].isLowSurrogate()) {
              throw JsonParseException("Unpaired high surrogate in JSON string.")
            }
            sb.append(c)
            sb.append(src[pos++])
          }
          c.isLowSurrogate() -> throw JsonParseException("Unpaired low surrogate in JSON string.")
          else -> sb.append(c)
        }
      }
      throw JsonParseException("Unterminated JSON string.")
    }

    private fun parseHex4(): Int {
      if (pos + 4 > src.length) throw JsonParseException("Truncated \\u escape in JSON string.")
      var value = 0
      repeat(4) {
        val digit =
          when (val ch = src[pos++]) {
            in '0'..'9' -> ch - '0'
            in 'a'..'f' -> ch - 'a' + 10
            in 'A'..'F' -> ch - 'A' + 10
            else -> throw JsonParseException("Invalid hex digit '$ch' in JSON escape.")
          }
        value = (value shl 4) or digit
      }
      return value
    }

    private fun parseNumber(): JsonValue {
      val start = pos
      if (src[pos] == '-') pos++
      if (pos >= src.length) throw JsonParseException("Invalid JSON number.")
      if (src[pos] == '0') {
        pos++
        if (pos < src.length && src[pos] in '0'..'9') {
          throw JsonParseException("Leading zero in JSON number.")
        }
      } else if (src[pos] in '1'..'9') {
        while (pos < src.length && src[pos] in '0'..'9') pos++
      } else {
        throw JsonParseException("Invalid JSON number at index $start.")
      }
      var isFloat = false
      if (pos < src.length && src[pos] == '.') {
        isFloat = true
        pos++
        if (pos >= src.length || src[pos] !in '0'..'9') {
          throw JsonParseException("Invalid JSON fractional number.")
        }
        while (pos < src.length && src[pos] in '0'..'9') pos++
      }
      if (pos < src.length && (src[pos] == 'e' || src[pos] == 'E')) {
        isFloat = true
        pos++
        if (pos < src.length && (src[pos] == '+' || src[pos] == '-')) pos++
        if (pos >= src.length || src[pos] !in '0'..'9') {
          throw JsonParseException("Invalid JSON exponent.")
        }
        while (pos < src.length && src[pos] in '0'..'9') pos++
      }
      val token = src.substring(start, pos)
      if (!isFloat) {
        token.toLongOrNull()?.let { return JsonValue.IntVal(it) }
      }
      val dbl = token.toDoubleOrNull()
      if (dbl == null || !dbl.isFinite()) {
        throw JsonParseException("JSON number out of range.")
      }
      return JsonValue.FloatVal(dbl)
    }

    private fun expectLiteral(literal: String) {
      if (!src.startsWith(literal, pos)) {
        throw JsonParseException("Expected '$literal' at index $pos.")
      }
      pos += literal.length
    }

    private fun skipWs() {
      while (pos < src.length) {
        when (src[pos]) {
          ' ', '\t', '\r', '\n' -> pos++
          else -> return
        }
      }
    }
  }
}
