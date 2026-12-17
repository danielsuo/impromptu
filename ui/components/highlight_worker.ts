/**
 * @fileoverview Zero-dependency O(n) syntax tokenizer and dedicated Web Worker entry
 * (`/components/highlight_worker.js`) for fenced code blocks in `post_markdown.ts`.
 *
 * Returns contiguous typed `[start, end, kind]` character-offset spans so the main
 * thread builds safe `Text` + `<span class="imp-md-tok is-...">` DOM nodes with zero
 * `innerHTML` and byte-exact `textContent` / clipboard fidelity.
 */

/** Semantic syntax token category styled exclusively via `--imp-*` theme tokens. */
export type CodeTokenKind =
  | 'kw'
  | 'str'
  | 'com'
  | 'num'
  | 'type'
  | 'fn'
  | 'attr'
  | 'add'
  | 'del';

/** Half-open `[start, end, kind]` character span (`0 <= start < end <= code.length`). */
export type CodeTokenSpan = readonly [number, number, CodeTokenKind];

/** Request payload sent from `post_markdown.ts` to `/components/highlight_worker.js`. */
export interface CodeHighlightRequest {
  readonly id: number;
  readonly code: string;
  readonly lang: string;
  readonly maxTokens?: number;
}

/** Response payload posted back by `/components/highlight_worker.js`. */
export interface CodeHighlightResponse {
  readonly id: number;
  readonly spans: readonly CodeTokenSpan[];
}

/** Canonical normalized language identifier supported by `tokenizeCodeBlock`. */
export type NormalizedCodeLang =
  | ''
  | 'rust'
  | 'ts'
  | 'python'
  | 'json'
  | 'toml'
  | 'yaml'
  | 'shell'
  | 'go'
  | 'clike'
  | 'sql'
  | 'css'
  | 'html'
  | 'diff'
  | 'generic';

const DEFAULT_MAX_TOKENS = 6000;

const RUST_KEYWORDS = new Set([
  'as', 'async', 'await', 'break', 'const', 'continue', 'crate', 'dyn', 'else',
  'enum', 'extern', 'false', 'fn', 'for', 'if', 'impl', 'in', 'let', 'loop',
  'match', 'mod', 'move', 'mut', 'pub', 'ref', 'return', 'self', 'Self',
  'static', 'struct', 'super', 'trait', 'true', 'type', 'unsafe', 'use',
  'where', 'while',
]);

const RUST_TYPES = new Set([
  'bool', 'char', 'f32', 'f64', 'i8', 'i16', 'i32', 'i64', 'i128', 'isize',
  'str', 'u8', 'u16', 'u32', 'u64', 'u128', 'usize', 'Box', 'Cow', 'Err',
  'HashMap', 'HashSet', 'None', 'Ok', 'Option', 'Path', 'PathBuf', 'Result',
  'Some', 'String', 'Vec', 'Arc', 'Mutex', 'RwLock',
]);

const TS_KEYWORDS = new Set([
  'abstract', 'as', 'async', 'await', 'break', 'case', 'catch', 'class',
  'const', 'continue', 'debugger', 'declare', 'default', 'delete', 'do',
  'else', 'enum', 'export', 'extends', 'false', 'finally', 'for', 'from',
  'function', 'get', 'if', 'implements', 'import', 'in', 'instanceof',
  'interface', 'is', 'keyof', 'let', 'namespace', 'new', 'null', 'of',
  'override', 'private', 'protected', 'public', 'readonly', 'return',
  'satisfies', 'set', 'static', 'super', 'switch', 'this', 'throw', 'true',
  'try', 'type', 'typeof', 'undefined', 'var', 'void', 'while', 'with',
  'yield',
]);

const TS_TYPES = new Set([
  'Array', 'bigint', 'boolean', 'Date', 'Document', 'Element', 'Error',
  'HTMLElement', 'Map', 'never', 'Node', 'number', 'object', 'Partial',
  'Promise', 'Readonly', 'Record', 'RegExp', 'Set', 'string', 'symbol',
  'Uint8Array', 'unknown', 'WeakMap', 'WeakRef', 'WeakSet', 'Worker',
]);

const PY_KEYWORDS = new Set([
  'and', 'as', 'assert', 'async', 'await', 'break', 'case', 'class',
  'continue', 'def', 'del', 'elif', 'else', 'except', 'False', 'finally',
  'for', 'from', 'global', 'if', 'import', 'in', 'is', 'lambda', 'match',
  'None', 'nonlocal', 'not', 'or', 'pass', 'raise', 'return', 'self', 'True',
  'try', 'while', 'with', 'yield',
]);

const PY_TYPES = new Set([
  'Any', 'bool', 'bytes', 'Callable', 'dict', 'Exception', 'float',
  'frozenset', 'int', 'Iterable', 'Iterator', 'list', 'Mapping', 'object',
  'Optional', 'Path', 'Sequence', 'set', 'str', 'tuple', 'type', 'Union',
]);

const GO_KEYWORDS = new Set([
  'break', 'case', 'chan', 'const', 'continue', 'default', 'defer', 'else',
  'fallthrough', 'false', 'for', 'func', 'go', 'goto', 'if', 'import',
  'interface', 'iota', 'map', 'nil', 'package', 'range', 'return', 'select',
  'struct', 'switch', 'true', 'type', 'var',
]);

const GO_TYPES = new Set([
  'any', 'bool', 'byte', 'comparable', 'complex64', 'complex128', 'error',
  'float32', 'float64', 'int', 'int8', 'int16', 'int32', 'int64', 'rune',
  'string', 'uint', 'uint8', 'uint16', 'uint32', 'uint64', 'uintptr',
]);

const CLIKE_KEYWORDS = new Set([
  'abstract', 'auto', 'break', 'case', 'catch', 'class', 'const', 'constexpr',
  'continue', 'default', 'delete', 'do', 'else', 'enum', 'explicit', 'extern',
  'false', 'final', 'finally', 'for', 'fun', 'goto', 'guard', 'if',
  'implements', 'import', 'inline', 'interface', 'let', 'mutating',
  'namespace', 'new', 'nil', 'noexcept', 'null', 'nullptr', 'operator',
  'override', 'package', 'private', 'protected', 'protocol', 'public',
  'return', 'sealed', 'sizeof', 'static', 'struct', 'super', 'switch',
  'template', 'this', 'throw', 'throws', 'true', 'try', 'typedef', 'typename',
  'union', 'using', 'val', 'var', 'virtual', 'volatile', 'when', 'while',
]);

const CLIKE_TYPES = new Set([
  'bool', 'boolean', 'byte', 'char', 'double', 'float', 'int', 'int8_t',
  'int16_t', 'int32_t', 'int64_t', 'long', 'short', 'size_t', 'ssize_t',
  'string', 'uint8_t', 'uint16_t', 'uint32_t', 'uint64_t', 'unsigned', 'void',
]);

const SHELL_KEYWORDS = new Set([
  'break', 'case', 'continue', 'declare', 'do', 'done', 'elif', 'else', 'esac',
  'eval', 'exec', 'exit', 'export', 'false', 'fi', 'for', 'function', 'if',
  'in', 'local', 'readonly', 'return', 'select', 'set', 'shift', 'source',
  'then', 'trap', 'true', 'unset', 'until', 'while',
]);

const SQL_KEYWORDS = new Set([
  'add', 'all', 'alter', 'and', 'as', 'asc', 'begin', 'between', 'by', 'case',
  'cast', 'check', 'coalesce', 'commit', 'constraint', 'count', 'create',
  'cross', 'default', 'delete', 'desc', 'distinct', 'drop', 'else', 'end',
  'exists', 'false', 'foreign', 'from', 'full', 'group', 'having', 'if', 'in',
  'index', 'inner', 'insert', 'into', 'is', 'join', 'key', 'left', 'like',
  'limit', 'not', 'null', 'offset', 'on', 'or', 'order', 'outer', 'primary',
  'references', 'replace', 'returning', 'right', 'rollback', 'select', 'set',
  'table', 'then', 'transaction', 'true', 'union', 'unique', 'update', 'using',
  'values', 'view', 'when', 'where', 'with',
]);

const SQL_TYPES = new Set([
  'array', 'bigint', 'blob', 'bool', 'boolean', 'bytes', 'char', 'date',
  'datetime', 'decimal', 'double', 'float', 'float64', 'int', 'int64',
  'integer', 'json', 'jsonb', 'numeric', 'real', 'smallint', 'string', 'struct',
  'text', 'timestamp', 'uuid', 'varchar',
]);

const CSS_KEYWORDS = new Set([
  'auto', 'block', 'calc', 'clamp', 'color-mix', 'contain', 'flex', 'grid',
  'hidden', 'in', 'inherit', 'initial', 'inline', 'inline-flex', 'light-dark',
  'linear', 'max', 'min', 'none', 'normal', 'nowrap', 'oklab', 'oklch',
  'relative', 'solid', 'sticky', 'transparent', 'unset', 'var', 'visible',
]);

const TOML_YAML_KEYWORDS = new Set(['true', 'false', 'null', 'nan', 'inf']);

const EMPTY_SET = new Set<string>();

/**
 * Normalize a fenced code block language label to a supported grammar family.
 * Returns `''` for untagged or explicit plain-text fences.
 */
export function normalizeCodeLanguage(raw: string): NormalizedCodeLang {
  const clean = String(raw || '')
    .trim()
    .toLowerCase()
    .replace(/^language-/, '');
  if (!clean) return '';
  switch (clean) {
    case 'text':
    case 'txt':
    case 'plain':
    case 'plaintext':
    case 'none':
    case 'raw':
      return '';
    case 'rs':
    case 'rust':
      return 'rust';
    case 'ts':
    case 'tsx':
    case 'typescript':
    case 'js':
    case 'jsx':
    case 'mjs':
    case 'cjs':
    case 'javascript':
      return 'ts';
    case 'py':
    case 'python':
    case 'pyi':
    case 'starlark':
    case 'bzl':
      return 'python';
    case 'json':
    case 'jsonc':
    case 'jsonl':
      return 'json';
    case 'toml':
    case 'ini':
    case 'cfg':
    case 'conf':
      return 'toml';
    case 'yaml':
    case 'yml':
      return 'yaml';
    case 'sh':
    case 'bash':
    case 'zsh':
    case 'shell':
    case 'console':
    case 'tmux':
      return 'shell';
    case 'go':
    case 'golang':
      return 'go';
    case 'c':
    case 'h':
    case 'cc':
    case 'cpp':
    case 'cxx':
    case 'hpp':
    case 'java':
    case 'kt':
    case 'kotlin':
    case 'swift':
    case 'cs':
    case 'csharp':
    case 'proto':
    case 'textproto':
      return 'clike';
    case 'sql':
    case 'sqlite':
    case 'postgres':
    case 'postgresql':
      return 'sql';
    case 'css':
    case 'scss':
    case 'less':
      return 'css';
    case 'html':
    case 'htm':
    case 'xml':
    case 'svg':
      return 'html';
    case 'diff':
    case 'patch':
      return 'diff';
    default:
      return 'generic';
  }
}

function isAsciiDigit(ch: number): boolean {
  return ch >= 48 && ch <= 57;
}

function isHexDigit(ch: number): boolean {
  return (
    (ch >= 48 && ch <= 57) ||
    (ch >= 65 && ch <= 70) ||
    (ch >= 97 && ch <= 102)
  );
}

function isIdentStart(ch: number): boolean {
  return (
    (ch >= 65 && ch <= 90) ||
    (ch >= 97 && ch <= 122) ||
    ch === 95
  );
}

function isIdentContinue(ch: number): boolean {
  return isIdentStart(ch) || isAsciiDigit(ch);
}

function isUpperAscii(ch: number): boolean {
  return ch >= 65 && ch <= 90;
}

function scanLineEnd(code: string, from: number): number {
  const idx = code.indexOf('\n', from);
  return idx < 0 ? code.length : idx;
}

function scanQuotedString(
  code: string,
  start: number,
  quote: number,
  multiline: boolean,
): number {
  const len = code.length;
  let i = start + 1;
  while (i < len) {
    const c = code.charCodeAt(i);
    if (c === 92) {
      i += 2;
      continue;
    }
    if (c === quote) return i + 1;
    if (!multiline && c === 10) return i;
    i++;
  }
  return len;
}

function scanTripleString(code: string, start: number, delim: string): number {
  const end = code.indexOf(delim, start + 3);
  return end < 0 ? code.length : end + 3;
}

function scanRustRawString(code: string, start: number): number {
  const len = code.length;
  let i = start + 1;
  let hashes = 0;
  while (i < len && code.charCodeAt(i) === 35) {
    hashes++;
    i++;
  }
  if (i >= len || code.charCodeAt(i) !== 34) return -1;
  i++;
  while (i < len) {
    if (code.charCodeAt(i) === 34) {
      let matched = 0;
      while (
        matched < hashes &&
        i + 1 + matched < len &&
        code.charCodeAt(i + 1 + matched) === 35
      ) {
        matched++;
      }
      if (matched === hashes) return i + 1 + hashes;
    }
    i++;
  }
  return len;
}

function scanNumber(code: string, start: number): number {
  const len = code.length;
  let i = start;
  if (code.charCodeAt(i) === 48 && i + 1 < len) {
    const next = code.charCodeAt(i + 1);
    if (next === 120 || next === 88) {
      i += 2;
      while (i < len && (isHexDigit(code.charCodeAt(i)) || code.charCodeAt(i) === 95)) i++;
      return i;
    }
    if (next === 98 || next === 66 || next === 111 || next === 79) {
      i += 2;
      while (i < len && (isAsciiDigit(code.charCodeAt(i)) || code.charCodeAt(i) === 95)) i++;
      return i;
    }
  }
  while (i < len && (isAsciiDigit(code.charCodeAt(i)) || code.charCodeAt(i) === 95)) i++;
  if (
    i + 1 < len &&
    code.charCodeAt(i) === 46 &&
    isAsciiDigit(code.charCodeAt(i + 1))
  ) {
    i += 2;
    while (i < len && (isAsciiDigit(code.charCodeAt(i)) || code.charCodeAt(i) === 95)) i++;
  }
  if (i < len && (code.charCodeAt(i) === 101 || code.charCodeAt(i) === 69)) {
    let e = i + 1;
    if (e < len && (code.charCodeAt(e) === 43 || code.charCodeAt(e) === 45)) e++;
    if (e < len && isAsciiDigit(code.charCodeAt(e))) {
      i = e + 1;
      while (i < len && (isAsciiDigit(code.charCodeAt(i)) || code.charCodeAt(i) === 95)) i++;
    }
  }
  // Consume optional numeric unit/type suffixes (e.g. `64_u64`, `240ms`, `16px`).
  if (i < len && isIdentStart(code.charCodeAt(i))) {
    const sufStart = i;
    while (i < len && isIdentContinue(code.charCodeAt(i))) i++;
    if (i - sufStart > 6) i = sufStart;
  } else if (i < len && code.charCodeAt(i) === 37) {
    i++;
  }
  return i;
}

function skipHorizontalSpace(code: string, from: number): number {
  let i = from;
  while (i < code.length) {
    const c = code.charCodeAt(i);
    if (c !== 32 && c !== 9) break;
    i++;
  }
  return i;
}

function tokenizeDiff(code: string, limit: number): CodeTokenSpan[] {
  const out: CodeTokenSpan[] = [];
  const len = code.length;
  let i = 0;
  while (i < len && out.length < limit) {
    const end = scanLineEnd(code, i);
    if (end > i) {
      const c0 = code.charCodeAt(i);
      if (code.startsWith('@@', i)) {
        out.push([i, end, 'attr']);
      } else if (
        code.startsWith('diff ', i) ||
        code.startsWith('index ', i) ||
        code.startsWith('--- ', i) ||
        code.startsWith('+++ ', i)
      ) {
        out.push([i, end, 'com']);
      } else if (c0 === 43) {
        out.push([i, end, 'add']);
      } else if (c0 === 45) {
        out.push([i, end, 'del']);
      }
    }
    i = end < len ? end + 1 : len;
  }
  return out;
}

function tokenizeHtml(code: string, limit: number): CodeTokenSpan[] {
  const out: CodeTokenSpan[] = [];
  const len = code.length;
  let i = 0;
  while (i < len && out.length < limit) {
    if (code.startsWith('<!--', i)) {
      const close = code.indexOf('-->', i + 4);
      const end = close < 0 ? len : close + 3;
      out.push([i, end, 'com']);
      i = end;
      continue;
    }
    if (code.charCodeAt(i) === 60 && i + 1 < len) {
      let j = i + 1;
      if (code.charCodeAt(j) === 47 || code.charCodeAt(j) === 33 || code.charCodeAt(j) === 63) {
        j++;
      }
      if (j < len && isIdentStart(code.charCodeAt(j))) {
        while (
          j < len &&
          (isIdentContinue(code.charCodeAt(j)) ||
            code.charCodeAt(j) === 45 ||
            code.charCodeAt(j) === 58)
        ) {
          j++;
        }
        out.push([i, j, 'kw']);
        i = j;
        while (i < len && code.charCodeAt(i) !== 62 && out.length < limit) {
          const c = code.charCodeAt(i);
          if (c === 34 || c === 39) {
            const end = scanQuotedString(code, i, c, true);
            out.push([i, end, 'str']);
            i = end;
          } else if (isIdentStart(c)) {
            let k = i + 1;
            while (
              k < len &&
              (isIdentContinue(code.charCodeAt(k)) ||
                code.charCodeAt(k) === 45 ||
                code.charCodeAt(k) === 58)
            ) {
              k++;
            }
            out.push([i, k, 'attr']);
            i = k;
          } else {
            i++;
          }
        }
        if (i < len && code.charCodeAt(i) === 62 && out.length < limit) {
          out.push([i, i + 1, 'kw']);
          i++;
        }
        continue;
      }
    }
    i++;
  }
  return out;
}

function grammarSets(
  lang: NormalizedCodeLang,
): readonly [ReadonlySet<string>, ReadonlySet<string>] {
  switch (lang) {
    case 'rust':
      return [RUST_KEYWORDS, RUST_TYPES];
    case 'ts':
      return [TS_KEYWORDS, TS_TYPES];
    case 'python':
      return [PY_KEYWORDS, PY_TYPES];
    case 'go':
      return [GO_KEYWORDS, GO_TYPES];
    case 'clike':
      return [CLIKE_KEYWORDS, CLIKE_TYPES];
    case 'shell':
      return [SHELL_KEYWORDS, EMPTY_SET];
    case 'sql':
      return [SQL_KEYWORDS, SQL_TYPES];
    case 'css':
      return [CSS_KEYWORDS, EMPTY_SET];
    case 'toml':
    case 'yaml':
      return [TOML_YAML_KEYWORDS, EMPTY_SET];
    default:
      return [EMPTY_SET, EMPTY_SET];
  }
}

/**
 * Tokenize a source string into non-overlapping `[start, end, kind]` spans in O(n) time.
 * Zero external dependencies, zero backtracking regexes, safe in both Window and Worker.
 */
export function tokenizeCodeBlock(
  code: string,
  lang: string,
  maxTokens = DEFAULT_MAX_TOKENS,
): CodeTokenSpan[] {
  const norm = normalizeCodeLanguage(lang);
  if (!norm || !code || maxTokens <= 0) return [];
  const limit = Math.max(1, Math.floor(maxTokens));
  if (norm === 'diff') return tokenizeDiff(code, limit);
  if (norm === 'html') return tokenizeHtml(code, limit);

  const [keywords, types] = grammarSets(norm);
  const slashComments =
    norm === 'rust' ||
    norm === 'ts' ||
    norm === 'go' ||
    norm === 'clike' ||
    norm === 'json' ||
    norm === 'css' ||
    norm === 'generic';
  const blockComments = slashComments || norm === 'sql';
  const hashComments =
    norm === 'python' ||
    norm === 'shell' ||
    norm === 'toml' ||
    norm === 'yaml' ||
    norm === 'generic';
  const dashComments = norm === 'sql';
  const allowBacktick = norm === 'ts' || norm === 'go' || norm === 'shell' || norm === 'sql';
  const allowTriple = norm === 'python' || norm === 'toml';
  const caseInsensitiveKw = norm === 'sql';
  const pascalTypes =
    norm === 'rust' || norm === 'ts' || norm === 'python' || norm === 'go' || norm === 'clike';

  const out: CodeTokenSpan[] = [];
  const len = code.length;
  let i = 0;
  let atLineStart = true;

  while (i < len && out.length < limit) {
    const c = code.charCodeAt(i);
    if (c === 10) {
      atLineStart = true;
      i++;
      continue;
    }
    if (c === 32 || c === 9 || c === 13) {
      i++;
      continue;
    }

    const lineHead = atLineStart;
    atLineStart = false;

    // Line & block comments.
    if (slashComments && c === 47 && i + 1 < len && code.charCodeAt(i + 1) === 47) {
      const end = scanLineEnd(code, i + 2);
      out.push([i, end, 'com']);
      i = end;
      continue;
    }
    if (blockComments && c === 47 && i + 1 < len && code.charCodeAt(i + 1) === 42) {
      const close = code.indexOf('*/', i + 2);
      const end = close < 0 ? len : close + 2;
      out.push([i, end, 'com']);
      i = end;
      continue;
    }
    if (hashComments && c === 35) {
      const end = scanLineEnd(code, i + 1);
      out.push([i, end, 'com']);
      i = end;
      continue;
    }
    if (dashComments && c === 45 && i + 1 < len && code.charCodeAt(i + 1) === 45) {
      const end = scanLineEnd(code, i + 2);
      out.push([i, end, 'com']);
      i = end;
      continue;
    }

    // Rust attributes (`#[...]` / `#![...]`) and raw strings (`r#"..."#`).
    if (norm === 'rust' && c === 35) {
      const next = i + 1 < len ? code.charCodeAt(i + 1) : 0;
      if (next === 91 || (next === 33 && i + 2 < len && code.charCodeAt(i + 2) === 91)) {
        const close = code.indexOf(']', i + 2);
        const end = close < 0 ? scanLineEnd(code, i + 2) : close + 1;
        out.push([i, end, 'attr']);
        i = end;
        continue;
      }
    }
    if (norm === 'rust' && c === 114 && i + 1 < len) {
      const next = code.charCodeAt(i + 1);
      if (next === 34 || next === 35) {
        const end = scanRustRawString(code, i);
        if (end > i) {
          out.push([i, end, 'str']);
          i = end;
          continue;
        }
      }
    }

    // TOML `[section]` headers.
    if (norm === 'toml' && lineHead && c === 91) {
      const lineEnd = scanLineEnd(code, i + 1);
      const close = code.lastIndexOf(']', lineEnd);
      if (close > i) {
        out.push([i, close + 1, 'type']);
        i = close + 1;
        continue;
      }
    }

    // Decorators / annotations (`@name`), CSS at-rules & `--tokens`, shell `$VAR` / `--flag`.
    if (
      c === 64 &&
      (norm === 'ts' || norm === 'python' || norm === 'clike' || norm === 'css') &&
      i + 1 < len &&
      isIdentStart(code.charCodeAt(i + 1))
    ) {
      let j = i + 2;
      while (j < len && (isIdentContinue(code.charCodeAt(j)) || code.charCodeAt(j) === 45)) j++;
      out.push([i, j, norm === 'css' ? 'kw' : 'attr']);
      i = j;
      continue;
    }
    if (norm === 'css' && c === 45 && i + 1 < len && code.charCodeAt(i + 1) === 45) {
      let j = i + 2;
      while (j < len && (isIdentContinue(code.charCodeAt(j)) || code.charCodeAt(j) === 45)) j++;
      if (j > i + 2) {
        out.push([i, j, 'attr']);
        i = j;
        continue;
      }
    }
    if (norm === 'shell' && c === 36 && i + 1 < len) {
      const next = code.charCodeAt(i + 1);
      if (next === 123) {
        const close = code.indexOf('}', i + 2);
        const end = close < 0 ? scanLineEnd(code, i + 2) : close + 1;
        out.push([i, end, 'attr']);
        i = end;
        continue;
      }
      if (isIdentStart(next) || isAsciiDigit(next)) {
        let j = i + 2;
        while (j < len && isIdentContinue(code.charCodeAt(j))) j++;
        out.push([i, j, 'attr']);
        i = j;
        continue;
      }
    }
    if (
      norm === 'shell' &&
      c === 45 &&
      i + 1 < len &&
      (code.charCodeAt(i + 1) === 45 || isIdentStart(code.charCodeAt(i + 1))) &&
      (i === 0 || code.charCodeAt(i - 1) === 32 || code.charCodeAt(i - 1) === 9)
    ) {
      let j = i + 1;
      while (j < len && (isIdentContinue(code.charCodeAt(j)) || code.charCodeAt(j) === 45)) j++;
      if (j > i + 1) {
        out.push([i, j, 'attr']);
        i = j;
        continue;
      }
    }

    // Triple-quoted and single/double/backtick strings (plus Rust lifetimes).
    if (allowTriple && (code.startsWith('"""', i) || code.startsWith("'''", i))) {
      const end = scanTripleString(code, i, code.slice(i, i + 3));
      out.push([i, end, 'str']);
      i = end;
      continue;
    }
    if (c === 34) {
      const end = scanQuotedString(code, i, 34, norm === 'rust');
      if (norm === 'json') {
        const after = skipHorizontalSpace(code, end);
        out.push([i, end, after < len && code.charCodeAt(after) === 58 ? 'attr' : 'str']);
      } else {
        out.push([i, end, 'str']);
      }
      i = end;
      continue;
    }
    if (c === 39 && norm !== 'json') {
      if (norm === 'rust' && i + 1 < len && isIdentStart(code.charCodeAt(i + 1))) {
        let j = i + 2;
        while (j < len && isIdentContinue(code.charCodeAt(j))) j++;
        if (j >= len || code.charCodeAt(j) !== 39) {
          out.push([i, j, 'attr']);
          i = j;
          continue;
        }
      }
      const end = scanQuotedString(code, i, 39, false);
      out.push([i, end, 'str']);
      i = end;
      continue;
    }
    if (allowBacktick && c === 96) {
      const end = scanQuotedString(code, i, 96, true);
      out.push([i, end, 'str']);
      i = end;
      continue;
    }

    // Numeric literals (including negative numbers in JSON/TOML/YAML).
    if (
      isAsciiDigit(c) ||
      (c === 45 &&
        (norm === 'json' || norm === 'toml' || norm === 'yaml') &&
        i + 1 < len &&
        isAsciiDigit(code.charCodeAt(i + 1)))
    ) {
      const numStart = c === 45 ? i + 1 : i;
      const end = scanNumber(code, numStart);
      out.push([i, end, 'num']);
      i = end;
      continue;
    }

    // Identifiers, keywords, types, TOML/YAML keys, Rust macros, and function calls.
    if (isIdentStart(c)) {
      let j = i + 1;
      const allowHyphen = norm === 'toml' || norm === 'yaml' || norm === 'css';
      while (
        j < len &&
        (isIdentContinue(code.charCodeAt(j)) || (allowHyphen && code.charCodeAt(j) === 45))
      ) {
        j++;
      }
      const word = code.slice(i, j);
      const lookup = caseInsensitiveKw ? word.toLowerCase() : word;
      const after = skipHorizontalSpace(code, j);
      const nextCh = after < len ? code.charCodeAt(after) : 0;

      if (norm === 'json') {
        if (word === 'true' || word === 'false' || word === 'null') {
          out.push([i, j, 'kw']);
        }
      } else if (norm === 'toml' && lineHead && (nextCh === 61 || nextCh === 46)) {
        out.push([i, j, 'attr']);
      } else if (norm === 'yaml' && lineHead && nextCh === 58) {
        out.push([i, j, 'attr']);
      } else if (norm === 'rust' && j < len && code.charCodeAt(j) === 33) {
        out.push([i, j + 1, 'attr']);
        i = j + 1;
        continue;
      } else if (keywords.has(lookup)) {
        out.push([i, j, 'kw']);
      } else if (types.has(lookup) || (pascalTypes && isUpperAscii(c) && word.length > 1)) {
        out.push([i, j, 'type']);
      } else if (nextCh === 40 && norm !== 'toml' && norm !== 'yaml') {
        out.push([i, j, 'fn']);
      }
      i = j;
      continue;
    }

    i++;
  }

  return out;
}

interface HighlightWorkerGlobal {
  postMessage: (message: CodeHighlightResponse) => void;
  onmessage: ((ev: MessageEvent<unknown>) => void) | null;
}

function attachDedicatedWorkerListener(): void {
  if (typeof self === 'undefined' || typeof document !== 'undefined') return;
  const g = globalThis as unknown as {
    WorkerGlobalScope?: abstract new () => object;
  };
  if (typeof g.WorkerGlobalScope !== 'function') return;
  if (!(self instanceof g.WorkerGlobalScope) || 'onconnect' in self) return;

  const scope = self as unknown as HighlightWorkerGlobal;
  scope.onmessage = (ev: MessageEvent<unknown>) => {
    const req = ev.data as Partial<CodeHighlightRequest> | null;
    if (!req || typeof req.id !== 'number' || typeof req.code !== 'string') return;
    const lang = typeof req.lang === 'string' ? req.lang : '';
    const maxTokens =
      typeof req.maxTokens === 'number' && Number.isFinite(req.maxTokens) && req.maxTokens > 0
        ? req.maxTokens
        : DEFAULT_MAX_TOKENS;
    const spans = tokenizeCodeBlock(req.code, lang, maxTokens);
    scope.postMessage({id: req.id, spans});
  };
}

attachDedicatedWorkerListener();
