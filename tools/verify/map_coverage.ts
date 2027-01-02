// Deterministic test-coverage evaluator, ranked hole finder, --affected filter,
// and Markdown/JSON report + checklist formatter for map.json.
//
// Runtime: Node.js >= 22.18 (native erasable TypeScript; zero enum, namespace,
// or parameter properties). Zero timestamps for byte-identical output.

import {existsSync, readdirSync, readFileSync} from 'node:fs';
import {basename, extname, join, relative, resolve} from 'node:path';

import {
  type ActionEntry,
  cmpStr,
  type ElementSelectors,
  type EndpointEntry,
  inferPackage,
  type InlineRustTestBlock,
  isDownstreamStackDir,
  isImpromptuLayout,
  isTestFilePath,
  MAP_SCHEMA_VERSION,
  type MapReport,
  type ModalEntry,
  type SurfaceEntry,
  type SurfaceKind,
  toPosix,
  type ViewEntry,
} from './map_extract.ts';

/** Direct test-coverage verdict for one extracted surface item. */
export type CoverageStatus = 'covered' | 'uncovered';

/** Category of test suite providing coverage evidence. */
export type CoverageTier =
  | 'cdp'
  | 'ui_unit'
  | 'http_integration'
  | 'rust_integration'
  | 'rust_unit'
  | 'py_test'
  | 'visual_matrix';

/** Deterministic triage priority assigned to uncovered surface holes. */
export type HolePriority = 'P0' | 'P1' | 'P2' | 'P3';

/** Coverage evaluation record for a single extracted surface entry. */
export interface CoverageItem {
  readonly id: string;
  readonly kind: SurfaceKind;
  readonly subtype: string;
  readonly package: string;
  readonly file: string;
  readonly line: number;
  readonly label: string;
  readonly status: CoverageStatus;
  readonly priority: HolePriority;
  readonly test_files: readonly string[];
  readonly tiers: readonly CoverageTier[];
  readonly matched_signals: readonly string[];
  readonly reason?: string;
  readonly suggested_test: string;
  readonly selectors?: ElementSelectors;
}

/** Covered, uncovered, total, and percentage counts for one dimension. */
export interface DimensionStats {
  readonly total: number;
  readonly covered: number;
  readonly uncovered: number;
  readonly pct: number;
}

/** Per-dimension and overall coverage breakdown for one package. */
export interface PackageCoverage {
  readonly package: string;
  readonly views: DimensionStats;
  readonly modals: DimensionStats;
  readonly endpoints: DimensionStats;
  readonly actions: DimensionStats;
  readonly overall: DimensionStats;
}

/** Full deterministic coverage report emitted as coverage.json. */
export interface CoverageReport {
  readonly schema_version: number;
  readonly scope: string;
  readonly test_files_scanned: number;
  readonly inline_rust_test_files: number;
  readonly affected_files?: readonly string[];
  readonly summary: {
    readonly views: DimensionStats;
    readonly modals: DimensionStats;
    readonly endpoints: DimensionStats;
    readonly actions: DimensionStats;
    readonly overall: DimensionStats;
  };
  readonly by_package: readonly PackageCoverage[];
  readonly holes_by_priority: {
    readonly P0: number;
    readonly P1: number;
    readonly P2: number;
    readonly P3: number;
  };
  readonly items: readonly CoverageItem[];
  readonly holes: readonly CoverageItem[];
}

/** Single actionable verification item in an agent checklist. */
export interface ChecklistEntry {
  readonly id: string;
  readonly priority: HolePriority;
  readonly status: CoverageStatus;
  readonly kind: SurfaceKind;
  readonly subtype: string;
  readonly package: string;
  readonly location: string;
  readonly label: string;
  readonly suggested_test: string;
  readonly check: string;
}

/** Deterministic verification checklist emitted as checklist.json. */
export interface ChecklistReport {
  readonly schema_version: number;
  readonly scope: string;
  readonly mode: 'holes' | 'affected';
  readonly total: number;
  readonly items: readonly ChecklistEntry[];
}

/** Options controlling direct test-coverage evaluation. */
export interface CoverageOptions {
  readonly root: string;
  readonly map: MapReport;
  readonly inlineRustTests?: readonly InlineRustTestBlock[];
  readonly isExternalScope?: boolean;
  readonly affectedFiles?: readonly string[];
}

interface IndexedTestFile {
  readonly relPath: string;
  readonly displayPath: string;
  readonly pkg: string;
  readonly tier: CoverageTier;
  readonly lang: 'ts' | 'rs' | 'py';
  readonly code: string;
  readonly literals: ReadonlySet<string>;
  readonly pathLiterals: readonly string[];
  readonly methods: ReadonlySet<string>;
}

const IGNORED_DIRS = new Set([
  '.git',
  '.jj',
  '.hg',
  'node_modules',
  'target',
  'dist',
  'build',
  'out',
  '__pycache__',
  '.venv',
  'venv',
  'embedded_assets',
]);

const GENERIC_LABELS = new Set([
  'ok',
  'yes',
  'no',
  'on',
  'off',
  'all',
  'add',
  'new',
  'run',
  'go',
  'edit',
  'save',
  'send',
  'open',
  'view',
  'copy',
  'back',
  'next',
  'prev',
  'done',
  'more',
  'less',
  'show',
  'hide',
  'stop',
  'undo',
  'redo',
  'help',
  'info',
  'menu',
  'tabs',
  'list',
  'item',
  'name',
  'type',
  'none',
  'true',
  'false',
  'close',
  'clear',
  'reset',
  'retry',
  'apply',
  'pause',
  'cancel',
  'delete',
  'remove',
  'submit',
  'create',
  'update',
  'search',
  'filter',
  'reload',
  'resume',
  'select',
  'toggle',
  'trigger',
  'dismiss',
  'confirm',
  'refresh',
  'approve',
  'details',
  'options',
  'actions',
  'loading',
  'default',
  'settings',
  'continue',
  'btn',
  'button',
  'input',
  'dialog',
  'modal',
  'drawer',
  'sheet',
  'popover',
  'tool',
  'agent',
  'user',
  'body',
  'head',
  'header',
  'footer',
  'panel',
  'card',
  'form',
  'text',
  'icon',
  'label',
  'title',
  'value',
  'count',
  'badge',
  'chip',
  'link',
  'row',
  'tab',
  'mode',
  'role',
  'kind',
  'status',
  'state',
  'root',
  'main',
  'slot',
  'empty',
  'error',
  'el',
  'a',
  's',
  'b',
  'x',
]);

const GENERIC_CLASSES = new Set([
  'btn',
  'button',
  'active',
  'open',
  'hidden',
  'disabled',
  'selected',
  'primary',
  'secondary',
  'danger',
  'ghost',
  'muted',
  'row',
  'col',
  'tab',
  'tabs',
  'icon',
  'label',
  'title',
  'input',
  'select',
  'modal',
  'dialog',
  'drawer',
  'sheet',
  'popover',
  'menu',
  'link',
  'chip',
  'badge',
  'imp-btn',
  'imp-button',
  'imp-input',
  'imp-select',
  'imp-dialog',
  'imp-modal',
  'imp-drawer',
  'imp-sheet',
  'imp-popover',
  'imp-menu',
  'imp-tabs',
  'imp-chip',
  'imp-row',
  'imp-icon',
  'imp-muted',
  'imp-sr-only',
  'sr-only',
]);

const GENERIC_HTTP_PATHS = new Set([
  '/',
  '/healthz',
  '/readyz',
  '/pair',
  '/api/hello',
  '/.well-known/impromptu',
]);

const PRIORITY_ORDER: Record<HolePriority, number> = {P0: 0, P1: 1, P2: 2, P3: 3};

/**
 * Strips comments from TS/JS/Rust/Python source while preserving string
 * literals, returning both comment-free code and extracted string literals.
 */
export function stripCommentsAndExtractLiterals(
  src: string,
  lang: 'ts' | 'rs' | 'py',
): {code: string; literals: Set<string>; pathLiterals: string[]} {
  const out: string[] = [];
  const literals = new Set<string>();
  const pathLiterals: string[] = [];
  const n = src.length;
  let i = 0;
  let chunkStart = 0;

  const flush = (end: number): void => {
    if (end > chunkStart) out.push(src.slice(chunkStart, end));
  };

  const recordLit = (val: string): void => {
    if (!val || val.length > 256) return;
    if (!literals.has(val)) {
      literals.add(val);
      if (val.includes('/') && val.length <= 200) {
        pathLiterals.push(val);
      }
    }
  };

  const isPy = lang === 'py';
  const isRs = lang === 'rs';
  const isTs = lang === 'ts';

  while (i < n) {
    const cc = src.charCodeAt(i);
    // Fast skip for ordinary non-delimiter characters.
    if (
      cc !== 47 /* / */ &&
      cc !== 34 /* " */ &&
      cc !== 39 /* ' */ &&
      cc !== 96 /* ` */ &&
      cc !== 35 /* # */ &&
      cc !== 114 /* r */ &&
      cc !== 98 /* b */
    ) {
      i += 1;
      continue;
    }
    const ch = src[i]!;
    if (isPy) {
      if (cc === 35) {
        flush(i);
        const nl = src.indexOf('\n', i + 1);
        i = nl < 0 ? n : nl;
        out.push(' ');
        chunkStart = i;
        continue;
      }
      if (src.startsWith('"""', i) || src.startsWith("'''", i)) {
        const q = src.slice(i, i + 3);
        const close = src.indexOf(q, i + 3);
        const end = close < 0 ? n : close + 3;
        recordLit(src.slice(i + 3, close < 0 ? n : close));
        i = end;
        continue;
      }
    } else {
      if (cc === 47 && src.charCodeAt(i + 1) === 47) {
        flush(i);
        const nl = src.indexOf('\n', i + 2);
        i = nl < 0 ? n : nl;
        out.push(' ');
        chunkStart = i;
        continue;
      }
      if (cc === 47 && src.charCodeAt(i + 1) === 42) {
        flush(i);
        if (!isRs) {
          const close = src.indexOf('*/', i + 2);
          i = close < 0 ? n : close + 2;
        } else {
          let depth = 1;
          i += 2;
          while (i < n && depth > 0) {
            const c0 = src.charCodeAt(i);
            const c1 = src.charCodeAt(i + 1);
            if (c0 === 47 && c1 === 42) {
              depth += 1;
              i += 2;
            } else if (c0 === 42 && c1 === 47) {
              depth -= 1;
              i += 2;
            } else {
              i += 1;
            }
          }
        }
        out.push(' ');
        chunkStart = i;
        continue;
      }
      // Rust raw strings r#"..."#
      if (
        isRs &&
        ((cc === 114 && (src.charCodeAt(i + 1) === 34 || src.charCodeAt(i + 1) === 35)) ||
          (cc === 98 &&
            src.charCodeAt(i + 1) === 114 &&
            (src.charCodeAt(i + 2) === 34 || src.charCodeAt(i + 2) === 35)))
      ) {
        let j = cc === 114 ? i + 1 : i + 2;
        let hashes = 0;
        while (j < n && src.charCodeAt(j) === 35) {
          hashes += 1;
          j += 1;
        }
        if (src.charCodeAt(j) === 34) {
          const closing = '"' + '#'.repeat(hashes);
          const close = src.indexOf(closing, j + 1);
          const bodyEnd = close < 0 ? n : close;
          const end = close < 0 ? n : close + closing.length;
          recordLit(src.slice(j + 1, bodyEnd));
          i = end;
          continue;
        }
      }
    }

    if (cc === 34 || (cc === 39 && !isRs) || (cc === 96 && isTs)) {
      const bodyStart = i + 1;
      i += 1;
      let hasEsc = false;
      while (i < n) {
        const c = src.charCodeAt(i);
        if (c === cc) break;
        if (c === 92 /* \ */ && i + 1 < n) {
          hasEsc = true;
          i += 2;
          continue;
        }
        if (cc !== 96 && !isRs && c === 10) break;
        i += 1;
      }
      const bodyEnd = i;
      if (i < n && src.charCodeAt(i) === cc) i += 1;
      if (bodyEnd - bodyStart <= 256 && bodyEnd > bodyStart) {
        const raw = src.slice(bodyStart, bodyEnd);
        recordLit(
          hasEsc
            ? raw.replace(/\\(.)/gs, (_m, e: string) =>
                e === 'n' ? '\n' : e === 't' ? '\t' : e,
              )
            : raw,
        );
      }
      continue;
    }

    if (isRs && ch === "'") {
      if (src.charCodeAt(i + 1) === 92) {
        let j = i + 3;
        while (j < n && src.charCodeAt(j) !== 39 && src.charCodeAt(j) !== 10) j += 1;
        if (src.charCodeAt(j) === 39) {
          i = j + 1;
          continue;
        }
      } else if (i + 2 < n && src.charCodeAt(i + 2) === 39) {
        i += 3;
        continue;
      }
    }

    i += 1;
  }
  flush(n);

  return {code: out.join(''), literals, pathLiterals};
}

function detectHttpMethods(code: string): Set<string> {
  const methods = new Set<string>();
  const checks: Array<[string, RegExp]> = [
    ['GET', /\b(?:GET|get|fetch|navigate|uri)\b/],
    ['POST', /\bPOST\b|\.post\s*\(|post_json|http_post|send_post/],
    ['PUT', /\bPUT\b|\.put\s*\(|put_json|http_put/],
    ['PATCH', /\bPATCH\b|\.patch\s*\(|patch_json|http_patch/],
    ['DELETE', /\bDELETE\b|\.delete\s*\(|http_delete/],
    ['HEAD', /\bHEAD\b|\.head\s*\(/],
    ['OPTIONS', /\bOPTIONS\b|\.options\s*\(/],
    ['TRACE', /\bTRACE\b|Method::TRACE/],
  ];
  for (const [m, re] of checks) {
    if (re.test(code)) methods.add(m);
  }
  return methods;
}

function classifyTier(relPath: string, lang: 'ts' | 'rs' | 'py'): CoverageTier {
  const base = basename(relPath);
  if (base.includes('_cdp') || base.includes('cdp_')) return 'cdp';
  if (lang === 'ts') return 'ui_unit';
  if (lang === 'py') return 'py_test';
  if (relPath.startsWith('state/http/tests/') || relPath.startsWith('clients/web/tests/')) {
    return 'http_integration';
  }
  return 'rust_integration';
}

function discoverTestFiles(
  root: string,
  isImpromptu: boolean,
  inlineRustTests: readonly InlineRustTestBlock[],
  includeDownstreamDir?: string,
): IndexedTestFile[] {
  const paths: string[] = [];
  const recurse = (dir: string): void => {
    let entries;
    try {
      entries = readdirSync(dir, {withFileTypes: true});
    } catch {
      return;
    }
    entries.sort((a, b) => cmpStr(a.name, b.name));
    for (const ent of entries) {
      if (ent.name.startsWith('.') || ent.isSymbolicLink()) continue;
      const full = join(dir, ent.name);
      const rel = toPosix(relative(root, full));
      if (ent.isDirectory()) {
        if (IGNORED_DIRS.has(ent.name)) continue;
        if (
          dir === root &&
          isImpromptu &&
          ent.name !== includeDownstreamDir &&
          isDownstreamStackDir(root, ent.name)
        ) {
          continue;
        }
        if (
          isImpromptu &&
          (rel === 'specs' ||
            rel === 'skills' ||
            rel === 'tools/eval' ||
            rel === 'tools/fuzz' ||
            rel === 'tools/deploy' ||
            rel === 'clients/mobile')
        ) {
          continue;
        }
        recurse(full);
        continue;
      }
      if (!ent.isFile()) continue;
      if (rel === 'tools/verify/map.test.ts') continue;
      if (ent.name.endsWith('.d.ts')) continue;
      if (!isTestFilePath(rel)) continue;
      const ext = extname(ent.name).toLowerCase();
      if (
        ext === '.ts' ||
        ext === '.tsx' ||
        ext === '.js' ||
        ext === '.jsx' ||
        ext === '.mjs' ||
        ext === '.rs' ||
        ext === '.py'
      ) {
        // In tools/verify, skip unrelated verifier self-tests.
        if (isImpromptu && rel.startsWith('tools/verify/')) continue;
        paths.push(rel);
      }
    }
  };
  recurse(root);
  paths.sort(cmpStr);

  const indexed: IndexedTestFile[] = [];
  for (const rel of paths) {
    const ext = extname(rel).toLowerCase();
    const lang: 'ts' | 'rs' | 'py' = ext === '.rs' ? 'rs' : ext === '.py' ? 'py' : 'ts';
    const src = readFileSync(join(root, rel), 'utf8');
    const {code, literals, pathLiterals} = stripCommentsAndExtractLiterals(src, lang);
    indexed.push({
      relPath: rel,
      displayPath: rel,
      pkg: inferPackage(rel, isImpromptu),
      tier: classifyTier(rel, lang),
      lang,
      code,
      literals,
      pathLiterals,
      methods: detectHttpMethods(code),
    });
  }

  for (const blk of [...inlineRustTests].sort((a, b) => cmpStr(a.file, b.file))) {
    const {code, literals, pathLiterals} = stripCommentsAndExtractLiterals(blk.content, 'rs');
    indexed.push({
      relPath: blk.file,
      displayPath: `${blk.file}#cfg(test)`,
      pkg: blk.package,
      tier: 'rust_unit',
      lang: 'rs',
      code,
      literals,
      pathLiterals,
      methods: detectHttpMethods(code),
    });
  }

  return indexed;
}

function escapeRegex(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function isWordChar(cc: number): boolean {
  return (
    (cc >= 48 && cc <= 57) ||
    (cc >= 65 && cc <= 90) ||
    (cc >= 97 && cc <= 122) ||
    cc === 95
  );
}

const wordsCache = new WeakMap<IndexedTestFile, ReadonlySet<string>>();

/**
 * Sound prefilter: false only when some whole word of `val` never occurs in
 * the file, so callers can skip the exact substring scans below.
 */
function mayContain(tf: IndexedTestFile, val: string): boolean {
  let words = wordsCache.get(tf);
  if (!words) {
    const set = new Set<string>(tf.code.match(/\w+/g) ?? []);
    for (const lit of tf.literals) for (const w of lit.match(/\w+/g) ?? []) set.add(w);
    wordsCache.set(tf, (words = set));
  }
  for (const w of val.match(/\w+/g) ?? []) if (!words.has(w)) return false;
  return true;
}

function hasWord(code: string, word: string): boolean {
  let idx = code.indexOf(word);
  const len = word.length;
  while (idx >= 0) {
    const beforeOk = idx === 0 || !isWordChar(code.charCodeAt(idx - 1));
    const afterOk = idx + len >= code.length || !isWordChar(code.charCodeAt(idx + len));
    if (beforeOk && afterOk) return true;
    idx = code.indexOf(word, idx + 1);
  }
  return false;
}

function hasWordIn(tf: IndexedTestFile, word: string): boolean {
  return mayContain(tf, word) && hasWord(tf.code, word);
}

function isQuoteChar(cc: number): boolean {
  return cc === 34 || cc === 39 || cc === 96;
}

function hasQuotedOrAttr(tf: IndexedTestFile, val: string): boolean {
  if (tf.literals.has(val)) return true;
  if (!mayContain(tf, val)) return false;
  const code = tf.code;
  const len = val.length;
  let idx = code.indexOf(val);
  while (idx >= 0) {
    if (
      idx > 0 &&
      idx + len < code.length &&
      isQuoteChar(code.charCodeAt(idx - 1)) &&
      isQuoteChar(code.charCodeAt(idx + len))
    ) {
      return true;
    }
    idx = code.indexOf(val, idx + 1);
  }
  return false;
}

function isSpecificLabel(raw: string | undefined, tag?: string): boolean {
  if (!raw) return false;
  const t = raw.trim();
  if (t.length < 4) return false;
  if (tag && t.toLowerCase() === tag.toLowerCase()) return false;
  if (t === '<module>' || t === '<element>' || t.startsWith('this.')) return false;
  if (GENERIC_LABELS.has(t.toLowerCase())) return false;
  return true;
}

function isGenericOrShortLabel(raw: string): boolean {
  const t = raw.trim();
  return t.length < 4 || GENERIC_LABELS.has(t.toLowerCase());
}

function isSpecificClass(cls: string): boolean {
  return cls.length >= 6 && cls.includes('-') && !GENERIC_CLASSES.has(cls.toLowerCase());
}

function isCssIdentChar(cc: number): boolean {
  return isWordChar(cc) || cc === 45 /* - */;
}

function hasCssToken(code: string, needle: string): boolean {
  const len = needle.length;
  let idx = code.indexOf(needle);
  while (idx >= 0) {
    if (idx + len >= code.length || !isCssIdentChar(code.charCodeAt(idx + len))) {
      return true;
    }
    idx = code.indexOf(needle, idx + 1);
  }
  return false;
}

function hasDirectDatasetMatch(code: string, dsKey: string, val: string): boolean {
  const dot = `dataset.${dsKey}`;
  const sq = `dataset['${dsKey}']`;
  const dq = `dataset["${dsKey}"]`;
  if (!code.includes(dot) && !code.includes(sq) && !code.includes(dq)) return false;
  if (!code.includes(val)) return false;
  const escVal = escapeRegex(val);
  const re = new RegExp(
    `dataset(?:\\.${dsKey}|\\[['"]${dsKey}['"]\\])\\s*(?:===?|,)\\s*['"\`]${escVal}['"\`]`,
  );
  return re.test(code);
}

function matchSelectors(
  tf: IndexedTestFile,
  sel: ElementSelectors | undefined,
  targets = false,
): string | undefined {
  if (!sel) return undefined;
  const attrPairs: Array<[string, string | undefined, string]> = [
    ['data-imp-id', sel.imp_id, 'impId'],
    ['data-testid', sel.testid, 'testid'],
    ['data-action', sel.action, 'action'],
    ['data-part', sel.part, 'part'],
    ['data-command', sel.command, 'command'],
    ['data-tab-id', sel.tab_id, 'tabId'],
  ];
  for (const [attr, val, dsKey] of attrPairs) {
    if (!val || !mayContain(tf, val)) continue;
    const isStrongIdAttr = attr === 'data-testid' || attr === 'data-imp-id';
    const isGeneric = GENERIC_LABELS.has(val.toLowerCase());
    const isCompound = (val.includes('-') || val.includes('_')) && !isGeneric;
    const isGenericSingle = !isStrongIdAttr && !isCompound && (isGeneric || val.length < 4);
    const hasExactAttr =
      tf.code.includes(`${attr}="${val}"`) ||
      tf.code.includes(`${attr}='${val}'`) ||
      tf.code.includes(`${attr}=${val}]`) ||
      tf.code.includes(`${attr}=\\"${val}\\"`);
    if (hasExactAttr || hasDirectDatasetMatch(tf.code, dsKey, val)) {
      if (!isGenericSingle || targets) {
        return `${attr}=${val}`;
      }
      continue;
    }
    const allowLoose =
      isStrongIdAttr || (val.length >= 4 && (isCompound || (targets && !isGeneric)));
    if (
      allowLoose &&
      (tf.code.includes(`dataset.${dsKey}`) ||
        tf.code.includes(`dataset['${dsKey}']`) ||
        tf.code.includes(`dataset["${dsKey}"]`) ||
        tf.code.includes(attr)) &&
      hasQuotedOrAttr(tf, val)
    ) {
      return `${attr}=${val}`;
    }
  }
  if (sel.id && sel.id.length >= 3 && mayContain(tf, sel.id)) {
    if (
      hasCssToken(tf.code, `#${sel.id}`) ||
      tf.code.includes(`id="${sel.id}"`) ||
      tf.code.includes(`id='${sel.id}'`) ||
      (tf.code.includes('getElementById') && tf.literals.has(sel.id))
    ) {
      return `#${sel.id}`;
    }
  }
  if (sel.name && sel.name.length >= 4 && !GENERIC_LABELS.has(sel.name.toLowerCase())) {
    if (
      tf.code.includes(`name="${sel.name}"`) ||
      tf.code.includes(`name='${sel.name}'`)
    ) {
      return `name=${sel.name}`;
    }
  }
  if (sel.aria_label && sel.aria_label.length >= 3 && mayContain(tf, sel.aria_label)) {
    if (
      tf.code.includes(`aria-label="${sel.aria_label}"`) ||
      tf.code.includes(`aria-label='${sel.aria_label}'`) ||
      (isSpecificLabel(sel.aria_label) && hasQuotedOrAttr(tf, sel.aria_label))
    ) {
      return `aria-label=${sel.aria_label}`;
    }
  }
  for (const cls of sel.classes ?? []) {
    if (!isSpecificClass(cls) || !mayContain(tf, cls)) continue;
    if (hasCssToken(tf.code, `.${cls}`) || tf.literals.has(cls)) {
      return `.${cls}`;
    }
  }
  return undefined;
}

function hasAnyStableSelector(sel: ElementSelectors | undefined): boolean {
  if (!sel) return false;
  return Boolean(
    sel.imp_id ||
      sel.testid ||
      sel.action ||
      sel.part ||
      sel.command ||
      sel.tab_id ||
      sel.id ||
      sel.aria_label ||
      (sel.name && sel.name.length >= 4) ||
      (sel.classes && sel.classes.some(isSpecificClass)),
  );
}

const targetsCache = new WeakMap<IndexedTestFile, Map<string, boolean>>();

/** Memoized per (test file, source file); thousands of entries share a file. */
function testTargetsModule(tf: IndexedTestFile, entryFile: string): boolean {
  let byFile = targetsCache.get(tf);
  if (!byFile) targetsCache.set(tf, (byFile = new Map()));
  let hit = byFile.get(entryFile);
  if (hit === undefined) byFile.set(entryFile, (hit = computeTargetsModule(tf, entryFile)));
  return hit;
}

function computeTargetsModule(tf: IndexedTestFile, entryFile: string): boolean {
  const stem = basename(entryFile, extname(entryFile));
  if (stem === 'index' || stem === 'mod' || stem === 'lib') {
    const parent = basename(entryFile.slice(0, Math.max(0, entryFile.lastIndexOf('/'))));
    return tf.code.includes(entryFile) || (parent.length >= 3 && tf.relPath.includes(`/${parent}/`));
  }
  if (tf.code.includes(`/${stem}.`) || tf.code.includes(`/${stem}'`) || tf.code.includes(`/${stem}"`)) {
    return true;
  }
  const hyphen = stem.replace(/_/g, '-');
  if (entryFile.startsWith('clients/web/components/') && tf.code.includes(`imp-${hyphen}`)) {
    return true;
  }
  const testStem = basename(tf.relPath).toLowerCase();
  return testStem.includes(stem.toLowerCase());
}

function testReferencesPackage(tf: IndexedTestFile, pkg: string): boolean {
  if (tf.pkg === pkg) return true;
  const crate = `impromptu_${pkg.replace(/[^a-zA-Z0-9]/g, '_')}`;
  return (
    tf.code.includes(`packages/${pkg}/`) ||
    tf.code.includes(`../${pkg}/ui/`) ||
    tf.code.includes(crate) ||
    tf.code.includes(`'${pkg}.`) ||
    tf.code.includes(`"${pkg}.`) ||
    (pkg === 'agent' && (tf.code.includes('impromptu_agents') || tf.code.includes('agent/ui/')))
  );
}

function computePriority(entry: SurfaceEntry): HolePriority {
  if (entry.kind === 'view') {
    return entry.subtype === 'page' ? 'P0' : 'P1';
  }
  if (entry.kind === 'modal') {
    if (entry.subtype === 'confirm_gate') return 'P0';
    if (entry.subtype === 'popover' || entry.subtype === 'menu') return 'P2';
    return 'P1';
  }
  if (entry.kind === 'endpoint') {
    if (entry.subtype === 'http') {
      const mutating =
        entry.method === 'POST' ||
        entry.method === 'PUT' ||
        entry.method === 'PATCH' ||
        entry.method === 'DELETE';
      const sensitive = /\/(auth|admin|tokens|invites|scopes|members)\b/.test(entry.path);
      return mutating || sensitive ? 'P0' : 'P1';
    }
    return 'P1';
  }
  if (entry.subtype === 'command' || entry.subtype === 'shortcut') return 'P2';
  if (entry.subtype === 'control') {
    if (
      hasAnyStableSelector(entry.selectors) ||
      (entry.explicit_label !== false && isSpecificLabel(entry.label, entry.tag))
    ) {
      return 'P2';
    }
    return 'P3';
  }
  return 'P3';
}

function suggestTestTarget(
  root: string,
  entry: SurfaceEntry,
  isImpromptu: boolean,
): string {
  if (!isImpromptu) {
    if (entry.package !== 'root' && existsSync(join(root, 'packages', entry.package, 'tests'))) {
      return `packages/${entry.package}/tests/`;
    }
    return 'tests/';
  }
  const isUi = entry.kind !== 'endpoint' || entry.file.startsWith('clients/web/');
  if (entry.package === 'clients/web') return 'clients/web/tests/';
  if (entry.package === 'agent') {
    return entry.kind !== 'endpoint' ? 'agent/ui/tests/' : 'agent/tests/';
  }
  if (
    entry.package === 'core' ||
    entry.package === 'imp' ||
    entry.package.startsWith('state/')
  ) {
    return `${entry.package}/tests/`;
  }
  if (isUi && existsSync(join(root, 'packages', entry.package, 'ui', 'tests'))) {
    return `packages/${entry.package}/ui/tests/`;
  }
  if (entry.kind !== 'endpoint') {
    return `packages/${entry.package}/ui/tests/`;
  }
  return `packages/${entry.package}/tests/`;
}

function buildHttpPathMatcher(
  path: string,
  staticSiblingsByPrefix: ReadonlyMap<string, ReadonlySet<string>>,
): {regex: RegExp; anchor: string} | null {
  if (path.startsWith('<')) return null;
  if (path === '/') {
    return {
      regex: /^(?:https?:\/\/[^/]+|\$\{[^}]+\}|\{[^}]+\})?\/(?:\?.*)?$/,
      anchor: '/',
    };
  }
  const segments = path.split('/').slice(1);
  let pattern = '';
  let prefixSoFar = '';
  let anchor = '';
  for (const seg of segments) {
    if (seg === '') {
      pattern += '\\/';
      continue;
    }
    if (seg.startsWith('{*') && seg.endsWith('}')) {
      pattern += '\\/[^\\s"\'`?#]+';
      break;
    }
    if (seg.startsWith('{') && seg.endsWith('}')) {
      const siblings = staticSiblingsByPrefix.get(prefixSoFar);
      const neg =
        siblings && siblings.size > 0
          ? `(?!(?:${[...siblings].sort(cmpStr).map(escapeRegex).join('|')})(?:$|\\/|\\?|#))`
          : '';
      pattern += `\\/${neg}(?:\\$\\{[^}]+\\}|\\{[^}]+\\}|[^\\s/"'\`?#]+)`;
      prefixSoFar += '/{}';
    } else {
      pattern += `\\/${escapeRegex(seg)}`;
      prefixSoFar += `/${seg}`;
      if (!anchor || seg.length > anchor.length) anchor = `/${seg}`;
    }
  }
  return {
    regex: new RegExp(
      `^(?:https?:\\/\\/[^/]+|\\$\\{[^}]+\\}|\\{[^}]+\\})?${pattern}(?:[?#].*)?$`,
    ),
    anchor: anchor || '/',
  };
}

function loadVisualMatrixPages(root: string): {
  pages: Set<string>;
  hasCrawler: boolean;
} {
  const vmPath = join(root, 'tools', 'verify', 'visual_matrix.json');
  const crawlerPath = join(root, 'clients', 'web', 'tests', 'surface_crawler_cdp.test.ts');
  const pages = new Set<string>();
  if (existsSync(vmPath)) {
    try {
      const doc = JSON.parse(readFileSync(vmPath, 'utf8')) as {
        views?: Array<{page?: string; web?: boolean}>;
      };
      for (const v of doc.views ?? []) {
        if (v.web && typeof v.page === 'string' && v.page) pages.add(v.page);
      }
    } catch {
      // Ignore malformed visual_matrix.json when outside repo conventions.
    }
  }
  return {pages, hasCrawler: existsSync(crawlerPath)};
}

function makeStats(total: number, covered: number): DimensionStats {
  const uncovered = total - covered;
  const pct = total === 0 ? 100 : Math.round((covered / total) * 1000) / 10;
  return {total, covered, uncovered, pct};
}

/** Evaluates direct test coverage and ranked holes for every extracted item. */
export function evaluateCoverage(opts: CoverageOptions): CoverageReport {
  const root = resolve(opts.root);
  const isImpromptu = !opts.isExternalScope && isImpromptuLayout(root);
  const scopeTop =
    isImpromptu && opts.map.scope && opts.map.scope !== '.'
      ? opts.map.scope.split('/')[0]
      : undefined;
  const tests = discoverTestFiles(root, isImpromptu, opts.inlineRustTests ?? [], scopeTop);
  const vm = loadVisualMatrixPages(root);

  const testsByPkg = new Map<string, IndexedTestFile[]>();
  const uiTests: IndexedTestFile[] = [];
  for (const tf of tests) {
    const list = testsByPkg.get(tf.pkg) ?? [];
    list.push(tf);
    testsByPkg.set(tf.pkg, list);
    if (tf.lang === 'ts' || tf.tier === 'cdp') uiTests.push(tf);
  }

  // Pre-compute shared HTTP paths, static sibling segments, and shared RPC names.
  const httpPathPkgs = new Map<string, Set<string>>();
  const staticSiblings = new Map<string, Set<string>>();
  const rpcPathPkgs = new Map<string, Set<string>>();
  for (const ep of opts.map.endpoints) {
    if (ep.subtype === 'http') {
      const s = httpPathPkgs.get(ep.path) ?? new Set<string>();
      s.add(ep.package);
      httpPathPkgs.set(ep.path, s);
      if (ep.path.startsWith('/') && ep.path !== '/') {
        const segs = ep.path.split('/').slice(1);
        let pref = '';
        for (const seg of segs) {
          if (!seg) continue;
          if (seg.startsWith('{') && seg.endsWith('}')) {
            pref += '/{}';
          } else {
            const set = staticSiblings.get(pref) ?? new Set<string>();
            set.add(seg);
            staticSiblings.set(pref, set);
            pref += `/${seg}`;
          }
        }
      }
    } else if (ep.subtype === 'rpc') {
      const s = rpcPathPkgs.get(ep.path) ?? new Set<string>();
      s.add(ep.package);
      rpcPathPkgs.set(ep.path, s);
    }
  }

  const pkgRefCache = new Map<string, Set<IndexedTestFile>>();
  const testsRefPkg = (pkg: string): ReadonlySet<IndexedTestFile> => {
    const cached = pkgRefCache.get(pkg);
    if (cached) return cached;
    const set = new Set<IndexedTestFile>();
    for (const t of tests) {
      if (testReferencesPackage(t, pkg)) set.add(t);
    }
    pkgRefCache.set(pkg, set);
    return set;
  };

  const uiCandidatesCache = new Map<string, IndexedTestFile[]>();
  const uiCandidatesFor = (pkg: string): readonly IndexedTestFile[] => {
    const cached = uiCandidatesCache.get(pkg);
    if (cached) return cached;
    if (!isImpromptu) {
      const list = tests.filter((t) => t.pkg === pkg || t.pkg === 'root');
      uiCandidatesCache.set(pkg, list);
      return list;
    }
    const refs = testsRefPkg(pkg);
    const list = uiTests.filter((t) => {
      if (t.pkg === pkg) return true;
      if (pkg === 'clients/web') return false;
      if (t.pkg === 'clients/web' || t.pkg === 'workbench' || t.tier === 'cdp') {
        return refs.has(t);
      }
      return false;
    });
    uiCandidatesCache.set(pkg, list);
    return list;
  };

  const finalize = (
    entry: SurfaceEntry,
    subtype: string,
    hits: Map<string, CoverageTier>,
    signals: Set<string>,
    reason?: string,
    selectors?: ElementSelectors,
  ): CoverageItem => {
    const testFiles = [...hits.keys()].sort(cmpStr);
    const tiers = [...new Set(hits.values())].sort(cmpStr);
    const status: CoverageStatus = testFiles.length > 0 ? 'covered' : 'uncovered';
    return {
      id: entry.id,
      kind: entry.kind,
      subtype,
      package: entry.package,
      file: entry.file,
      line: entry.line,
      label: entry.label,
      status,
      priority: computePriority(entry),
      test_files: testFiles,
      tiers,
      matched_signals: [...signals].sort(cmpStr),
      ...(status === 'uncovered' && reason ? {reason} : {}),
      suggested_test: suggestTestTarget(root, entry, isImpromptu),
      ...(selectors ? {selectors} : {}),
    };
  };

  const evalView = (v: ViewEntry): CoverageItem => {
    const hits = new Map<string, CoverageTier>();
    const signals = new Set<string>();
    const record = (tf: IndexedTestFile, sig: string): void => {
      hits.set(tf.displayPath, tf.tier);
      signals.add(sig);
    };

    if (v.subtype === 'page') {
      if (vm.pages.has(v.name) && vm.hasCrawler) {
        hits.set('tools/verify/visual_matrix.json', 'visual_matrix');
        hits.set('clients/web/tests/surface_crawler_cdp.test.ts', 'cdp');
        signals.add(`visual_matrix:${v.name}`);
      }
      const viewParamRe = new RegExp(`view=${escapeRegex(v.name)}(?![A-Za-z0-9_-])`);
      for (const tf of uiTests) {
        if (
          (tf.code.includes(`view=${v.name}`) && viewParamRe.test(tf.code)) ||
          tf.code.includes(`navigateView('${v.name}'`) ||
          tf.code.includes(`navigateView("${v.name}"`) ||
          tf.code.includes(`data-wb-view="${v.name}"`) ||
          tf.code.includes(`data-wb-view='${v.name}'`) ||
          (v.widget && tf.literals.has(v.widget))
        ) {
          record(tf, `page:${v.name}`);
        }
      }
    } else if (v.subtype === 'detail_view' || v.subtype === 'block') {
      const pool = isImpromptu ? tests : uiCandidatesFor(v.package);
      for (const tf of pool) {
        if (tf.literals.has(v.name) || (v.widget && tf.literals.has(v.widget))) {
          record(tf, `widget:${v.name}`);
        }
      }
    } else if (v.subtype === 'alias' || v.subtype === 'route') {
      const viewParamRe = new RegExp(`view=${escapeRegex(v.name)}(?![A-Za-z0-9_-])`);
      for (const tf of uiTests) {
        if (
          (tf.code.includes(`view=${v.name}`) && viewParamRe.test(tf.code)) ||
          tf.code.includes(`navigateView('${v.name}'`) ||
          tf.code.includes(`navigateView("${v.name}"`) ||
          (tf.pkg === v.package && tf.literals.has(v.name) && (tf.code.includes('alias') || tf.code.includes('PAGE_ID') || tf.code.includes('view')))
        ) {
          record(tf, `route:${v.name}`);
        }
      }
    } else if (v.subtype === 'aux_view') {
      for (const tf of uiTests) {
        if (
          tf.literals.has(v.name) &&
          (tf.pkg === v.package || (v.parent_page && tf.code.includes(v.parent_page))) &&
          (tf.code.includes('aux') || tf.code.includes('Aux'))
        ) {
          record(tf, `aux:${v.parent_page ?? ''}/${v.name}`);
        }
      }
    } else if (v.subtype === 'declarative_view') {
      for (const tf of uiCandidatesFor(v.package)) {
        if (tf.code.includes(`${v.name}.view.json`) || (tf.literals.has(v.name) && tf.code.includes('imp.view'))) {
          record(tf, `decl_view:${v.name}`);
        }
      }
    } else if (v.subtype === 'tab_bar') {
      for (const tf of uiCandidatesFor(v.package)) {
        const targets = testTargetsModule(tf, v.file);
        const selSig = matchSelectors(tf, v.selectors, targets);
        if (selSig) {
          record(tf, selSig);
          continue;
        }
        if (
          v.tabs &&
          v.tabs.length > 0 &&
          targets &&
          v.tabs.some((tid) => hasQuotedOrAttr(tf, tid))
        ) {
          record(tf, `tabs:${v.name}`);
        }
      }
    } else if (v.subtype === 'tab') {
      const tabParamRe = new RegExp(`tab=${escapeRegex(v.name)}(?![A-Za-z0-9_-])`);
      const isRegistryScope = Boolean(v.scope && (/(^|_)TABS$/i.test(v.scope) || /Tabs$/.test(v.scope)));
      for (const tf of uiCandidatesFor(v.package)) {
        if (
          tf.code.includes(`data-tab-id="${v.name}"`) ||
          tf.code.includes(`data-tab-id='${v.name}'`) ||
          (tf.code.includes(`tab=${v.name}`) && tabParamRe.test(tf.code)) ||
          (isRegistryScope && v.scope && hasWordIn(tf, v.scope) && (hasQuotedOrAttr(tf, v.name) || hasQuotedOrAttr(tf, v.label)))
        ) {
          record(tf, `tab:${v.name}`);
          continue;
        }
        const targets = testTargetsModule(tf, v.file);
        if (
          (isSpecificLabel(v.label) && hasQuotedOrAttr(tf, v.label)) ||
          (targets && (hasQuotedOrAttr(tf, v.name) || hasQuotedOrAttr(tf, v.label)))
        ) {
          record(tf, `tab:${v.name}`);
        }
      }
    }
    const reason =
      v.subtype === 'tab_bar' && !hasAnyStableSelector(v.selectors) && (!v.tabs || v.tabs.length === 0)
        ? 'no_stable_selector_or_tabs'
        : 'no_matching_test';
    return finalize(v, v.subtype, hits, signals, reason, v.selectors);
  };

  const evalModal = (m: ModalEntry): CoverageItem => {
    const hits = new Map<string, CoverageTier>();
    const signals = new Set<string>();
    const hasSel = hasAnyStableSelector(m.selectors);
    const hasSpecLabel =
      m.explicit_label !== false && isSpecificLabel(m.label, m.tag) && m.label !== m.scope;
    const scopeParts = (m.scope ?? '')
      .split('.')
      .filter(
        (p) =>
          p.length >= 6 &&
          p !== '<module>' &&
          p !== 'handler' &&
          p !== 'factory' &&
          p !== 'onAction' &&
          p !== 'registerWidgets' &&
          !p.startsWith('_'),
      );

    for (const tf of uiCandidatesFor(m.package)) {
      const targets = testTargetsModule(tf, m.file);
      const selSig = matchSelectors(tf, m.selectors, targets);
      if (selSig) {
        hits.set(tf.displayPath, tf.tier);
        signals.add(selSig);
        continue;
      }
      const mentionsTag =
        tf.code.includes(m.tag) ||
        (m.subtype === 'confirm_gate' && tf.code.includes('confirmGate')) ||
        (m.selectors?.role ? tf.code.includes(`role="${m.selectors.role}"`) : false);
      if (hasSpecLabel && mentionsTag && hasQuotedOrAttr(tf, m.label)) {
        hits.set(tf.displayPath, tf.tier);
        signals.add(`label:${m.label}`);
        continue;
      }
      if (!hasSel && !hasSpecLabel && mentionsTag && targets) {
        const hitScope = scopeParts.find((sp) => hasWordIn(tf, sp));
        if (hitScope) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`scope:${hitScope}+${m.tag}`);
        }
      }
    }
    const reason = !hasSel && !hasSpecLabel ? 'no_stable_selector_or_label' : 'no_matching_test';
    return finalize(m, m.subtype, hits, signals, reason, m.selectors);
  };

  const evalEndpoint = (ep: EndpointEntry): CoverageItem => {
    const hits = new Map<string, CoverageTier>();
    const signals = new Set<string>();

    if (ep.subtype === 'http') {
      const hasStaticSeg = ep.path
        .split('/')
        .some((seg) => seg.length > 0 && !seg.startsWith('{') && !seg.startsWith('<'));
      const isShared =
        !hasStaticSeg ||
        GENERIC_HTTP_PATHS.has(ep.path) ||
        (httpPathPkgs.get(ep.path)?.size ?? 0) > 1;
      const pool = isShared
        ? tests.filter(
            (t) =>
              t.pkg === ep.package ||
              (!isImpromptu && t.pkg === 'root') ||
              (t.pkg === 'imp' && testReferencesPackage(t, ep.package)),
          )
        : tests;
      const matcher = ep.dynamic_path ? null : buildHttpPathMatcher(ep.path, staticSiblings);
      const handlerLeaf =
        ep.handler && !ep.handler.startsWith('<') ? ep.handler.split('::').pop()! : '';

      for (const tf of pool) {
        if (handlerLeaf && handlerLeaf.length >= 5 && tf.pkg === ep.package && hasWordIn(tf, handlerLeaf)) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`handler:${handlerLeaf}`);
          continue;
        }
        const methodOk = ep.method === 'ANY' || tf.methods.has(ep.method);
        if (!methodOk) continue;
        const matchedConst = ep.const_names?.find((cn) => hasWordIn(tf, cn));
        if (matchedConst) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`const:${matchedConst}`);
          continue;
        }
        if (matcher && tf.code.includes(matcher.anchor)) {
          if (tf.pathLiterals.some((lit) => matcher.regex.test(lit))) {
            hits.set(tf.displayPath, tf.tier);
            signals.add(`${ep.method} ${ep.path}`);
          }
        }
      }
      return finalize(
        ep,
        ep.subtype,
        hits,
        signals,
        ep.dynamic_path ? 'dynamic_path_no_handler_test' : 'no_matching_test',
      );
    }

    if (ep.subtype === 'rpc') {
      const isShared = (rpcPathPkgs.get(ep.path)?.size ?? 0) > 1;
      const refs = testsRefPkg(ep.package);
      const pool = isShared
        ? tests.filter(
            (t) =>
              t.pkg === ep.package ||
              (!isImpromptu && t.pkg === 'root') ||
              refs.has(t),
          )
        : tests.filter(
            (t) =>
              !isImpromptu ||
              t.pkg === ep.package ||
              ep.package === 'core' ||
              ep.package.startsWith('state/') ||
              t.pkg === 'imp' ||
              t.pkg === 'clients/web' ||
              t.pkg === 'agent' ||
              refs.has(t),
          );
      for (const tf of pool) {
        if (tf.literals.has(ep.path)) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`rpc:${ep.path}`);
          continue;
        }
        const matchedConst = ep.const_names?.find((cn) => hasWordIn(tf, cn));
        if (matchedConst) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`const:${matchedConst}`);
        }
      }
      return finalize(ep, ep.subtype, hits, signals, 'no_matching_test');
    }

    // Plugin tool endpoint ([[tools]])
    const refs = testsRefPkg(ep.package);
    const pool = tests.filter(
      (t) =>
        !isImpromptu ||
        t.pkg === ep.package ||
        t.pkg === 'imp' ||
        t.pkg === 'agent' ||
        refs.has(t),
    );
    for (const tf of pool) {
      if (tf.literals.has(ep.path)) {
        hits.set(tf.displayPath, tf.tier);
        signals.add(`tool:${ep.path}`);
        continue;
      }
      const matchedConst = ep.const_names?.find((cn) => hasWordIn(tf, cn));
      if (matchedConst) {
        hits.set(tf.displayPath, tf.tier);
        signals.add(`const:${matchedConst}`);
      }
    }
    return finalize(ep, ep.subtype, hits, signals, 'no_matching_test');
  };

  const evalAction = (a: ActionEntry): CoverageItem => {
    const hits = new Map<string, CoverageTier>();
    const signals = new Set<string>();

    if (a.subtype === 'command' || a.subtype === 'shortcut') {
      const cmd = a.action_name;
      if (cmd) {
        for (const tf of tests) {
          if (tf.literals.has(cmd)) {
            hits.set(tf.displayPath, tf.tier);
            signals.add(`command:${cmd}`);
          } else if (a.subtype === 'shortcut' && a.chord && tf.pkg === a.package && tf.literals.has(a.chord)) {
            hits.set(tf.displayPath, tf.tier);
            signals.add(`chord:${a.chord}`);
          }
        }
      }
      return finalize(a, a.subtype, hits, signals, 'no_matching_test', a.selectors);
    }

    const candidates = uiCandidatesFor(a.package);
    const hasSel = hasAnyStableSelector(a.selectors);

    if (a.subtype === 'control') {
      const hasExplicit = a.explicit_label !== false;
      const labelIsTag = Boolean(a.tag && a.label.toLowerCase() === a.tag.toLowerCase());
      const labelIsSelectorOnly = Boolean(
        a.selectors &&
          (a.label === a.selectors.part ||
            a.label === a.selectors.action ||
            a.label === a.selectors.testid ||
            a.label === a.selectors.imp_id ||
            a.label === a.selectors.id),
      );
      const hasSpecLabel =
        hasExplicit && !labelIsTag && !labelIsSelectorOnly && isSpecificLabel(a.label, a.tag);
      for (const tf of candidates) {
        const targets = testTargetsModule(tf, a.file);
        const selSig = matchSelectors(tf, a.selectors, targets);
        if (selSig) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(selSig);
          continue;
        }
        if (
          a.selectors?.href &&
          a.selectors.href.length >= 2 &&
          a.selectors.href !== '#' &&
          tf.literals.has(a.selectors.href)
        ) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`href:${a.selectors.href}`);
          continue;
        }
        if (hasSpecLabel && hasQuotedOrAttr(tf, a.label)) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`label:${a.label}`);
          continue;
        }
        if (
          hasExplicit &&
          !labelIsTag &&
          !labelIsSelectorOnly &&
          a.label.trim().length >= 2 &&
          isGenericOrShortLabel(a.label) &&
          targets &&
          hasQuotedOrAttr(tf, a.label) &&
          (a.tag ? tf.code.includes(a.tag) || tf.code.includes('click') || tf.code.includes('imp-action') : true)
        ) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`module+label:${a.label}`);
        }
      }
      const reason =
        !hasSel && !hasSpecLabel && !a.selectors?.href
          ? 'no_stable_selector_or_label'
          : 'no_matching_test';
      return finalize(a, a.subtype, hits, signals, reason, a.selectors);
    }

    // Standalone event_binding
    const ev = a.events?.[0] ?? '';
    for (const tf of candidates) {
      const targets = testTargetsModule(tf, a.file);
      const selSig = hasSel ? matchSelectors(tf, a.selectors, targets) : undefined;
      if (!targets && !selSig) continue;
      if (a.delegated_actions && a.delegated_actions.length > 0) {
        const hitAct = a.delegated_actions.find((da) => hasQuotedOrAttr(tf, da));
        if (hitAct) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`delegated:${hitAct}`);
          continue;
        }
      }
      const mentionsEv =
        ev === 'keydown'
          ? tf.code.includes('keydown') ||
            tf.code.includes('KeyboardEvent') ||
            tf.code.includes('pressKey')
          : ev === 'click'
            ? tf.code.includes("'click'") ||
              tf.code.includes('"click"') ||
              tf.code.includes('.click(')
            : ev.length > 0 && hasQuotedOrAttr(tf, ev);
      if (!mentionsEv) continue;
      if (ev === 'keydown' && a.keys && a.keys.length > 0) {
        const hitKey = a.keys.find((k) => hasQuotedOrAttr(tf, k));
        if (hitKey) {
          hits.set(tf.displayPath, tf.tier);
          signals.add(`keydown:${hitKey}`);
        }
        continue;
      }
      if (selSig) {
        hits.set(tf.displayPath, tf.tier);
        signals.add(`${selSig}+${ev}`);
      }
    }
    const reason =
      !hasSel && (!a.keys || a.keys.length === 0) && (!a.delegated_actions || a.delegated_actions.length === 0)
        ? 'no_stable_selector_or_label'
        : 'no_matching_test';
    return finalize(a, a.subtype, hits, signals, reason, a.selectors);
  };

  const items: CoverageItem[] = [
    ...opts.map.views.map(evalView),
    ...opts.map.modals.map(evalModal),
    ...opts.map.endpoints.map(evalEndpoint),
    ...opts.map.actions.map(evalAction),
  ];

  return buildCoverageReportFromItems(
    opts.map.scope,
    items,
    tests.filter((t) => t.tier !== 'rust_unit').length,
    tests.filter((t) => t.tier === 'rust_unit').length,
    opts.affectedFiles,
  );
}

/** Rebuilds summary, per-package stats, and ranked holes from a subset of items. */
export function buildCoverageReportFromItems(
  scope: string,
  rawItems: readonly CoverageItem[],
  testFilesScanned: number,
  inlineRustTestFiles: number,
  affectedFiles?: readonly string[],
): CoverageReport {
  const items = [...rawItems].sort(
    (a, b) =>
      cmpStr(a.kind, b.kind) ||
      cmpStr(a.package, b.package) ||
      cmpStr(a.file, b.file) ||
      a.line - b.line ||
      cmpStr(a.id, b.id),
  );

  const countKind = (list: readonly CoverageItem[], kind?: SurfaceKind): DimensionStats => {
    let total = 0;
    let covered = 0;
    for (const it of list) {
      if (kind && it.kind !== kind) continue;
      total += 1;
      if (it.status === 'covered') covered += 1;
    }
    return makeStats(total, covered);
  };

  const byPkgMap = new Map<string, CoverageItem[]>();
  for (const it of items) {
    const list = byPkgMap.get(it.package) ?? [];
    list.push(it);
    byPkgMap.set(it.package, list);
  }
  const byPackage: PackageCoverage[] = [...byPkgMap.keys()]
    .sort(cmpStr)
    .map((pkg) => {
      const list = byPkgMap.get(pkg)!;
      return {
        package: pkg,
        views: countKind(list, 'view'),
        modals: countKind(list, 'modal'),
        endpoints: countKind(list, 'endpoint'),
        actions: countKind(list, 'action'),
        overall: countKind(list),
      };
    });

  const holes = items
    .filter((it) => it.status === 'uncovered')
    .sort(
      (a, b) =>
        PRIORITY_ORDER[a.priority] - PRIORITY_ORDER[b.priority] ||
        cmpStr(a.kind, b.kind) ||
        cmpStr(a.package, b.package) ||
        cmpStr(a.file, b.file) ||
        a.line - b.line ||
        cmpStr(a.id, b.id),
    );

  const holesByPriority = {P0: 0, P1: 0, P2: 0, P3: 0};
  for (const h of holes) holesByPriority[h.priority] += 1;

  return {
    schema_version: MAP_SCHEMA_VERSION,
    scope,
    test_files_scanned: testFilesScanned,
    inline_rust_test_files: inlineRustTestFiles,
    ...(affectedFiles ? {affected_files: [...affectedFiles].sort(cmpStr)} : {}),
    summary: {
      views: countKind(items, 'view'),
      modals: countKind(items, 'modal'),
      endpoints: countKind(items, 'endpoint'),
      actions: countKind(items, 'action'),
      overall: countKind(items),
    },
    by_package: byPackage,
    holes_by_priority: holesByPriority,
    items,
    holes,
  };
}

/** Normalizes changed file paths relative to `root` (POSIX, sorted, unique). */
export function normalizeChangedFiles(
  root: string,
  rawFiles: readonly string[],
): string[] {
  const absRoot = resolve(root);
  const out = new Set<string>();
  for (const raw of rawFiles) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const posix = toPosix(trimmed).replace(/^\.\//, '');
    if (trimmed.startsWith('/')) {
      const rel = toPosix(relative(absRoot, resolve(trimmed)));
      if (!rel.startsWith('..')) out.add(rel);
    } else {
      out.add(posix);
    }
  }
  return [...out].sort(cmpStr);
}

/**
 * Filters a map to entries affected by `changedFiles` (direct file
 * match, mirror/also_at match, or 1-hop reverse TS/JS import closure).
 */
export function filterAffectedMap(
  map: MapReport,
  changedFiles: readonly string[],
  importsByFile: ReadonlyMap<string, readonly string[]>,
): MapReport {
  const changed = new Set(changedFiles);
  const affectedSourceFiles = new Set(changedFiles);
  for (const [importer, deps] of importsByFile.entries()) {
    if (deps.some((d) => changed.has(d))) {
      affectedSourceFiles.add(importer);
    }
  }
  const isHit = (e: SurfaceEntry): boolean => {
    if (affectedSourceFiles.has(e.file)) return true;
    if (e.mirrors?.some((m) => changed.has(m))) return true;
    if (e.also_at?.some((loc) => changed.has(loc.replace(/:\d+$/, '')))) return true;
    return false;
  };
  const views = map.views.filter(isHit);
  const modals = map.modals.filter(isHit);
  const endpoints = map.endpoints.filter(isHit);
  const actions = map.actions.filter(isHit);
  return {
    ...map,
    counts: {
      views: views.length,
      modals: modals.length,
      endpoints: endpoints.length,
      actions: actions.length,
      total: views.length + modals.length + endpoints.length + actions.length,
    },
    views,
    modals,
    endpoints,
    actions,
  };
}

function fmtStat(s: DimensionStats): string {
  if (s.total === 0) return '—';
  return `${s.covered}/${s.total} (${s.pct.toFixed(1)}%)`;
}

function escMd(raw: string): string {
  return raw.replace(/\|/g, '\\|').replace(/\r?\n/g, ' ').trim();
}

/** Formats a concise, agent-readable `coverage_holes.md` report. */
export function formatCoverageHolesMarkdown(
  report: CoverageReport,
  maxHoles = 200,
): string {
  const lines: string[] = [];
  lines.push(`# Map Coverage & Holes Report (\`${report.scope}\`)`);
  lines.push('');
  lines.push(
    `Scanned **${report.test_files_scanned}** test files (+ **${report.inline_rust_test_files}** Rust files with inline \`#[cfg(test)]\` blocks).`,
  );
  if (report.affected_files) {
    lines.push(
      `Filtered by **${report.affected_files.length}** changed file(s): ${report.affected_files.map((f) => `\`${f}\``).join(', ') || '(none)'}.`,
    );
  }
  lines.push('');
  lines.push('## Overall Coverage');
  lines.push('');
  lines.push('| Dimension | Covered | Uncovered Holes | Total | Coverage |');
  lines.push('| --- | ---: | ---: | ---: | ---: |');
  const rows: Array<[string, DimensionStats]> = [
    ['Views', report.summary.views],
    ['Modals', report.summary.modals],
    ['Endpoints', report.summary.endpoints],
    ['UI Actions', report.summary.actions],
    ['**Overall**', report.summary.overall],
  ];
  for (const [name, s] of rows) {
    lines.push(`| ${name} | ${s.covered} | ${s.uncovered} | ${s.total} | ${s.pct.toFixed(1)}% |`);
  }
  lines.push('');
  lines.push(
    `Holes by priority: **P0** ${report.holes_by_priority.P0} · **P1** ${report.holes_by_priority.P1} · **P2** ${report.holes_by_priority.P2} · **P3** ${report.holes_by_priority.P3}`,
  );
  lines.push('');
  lines.push('## Per-Package Coverage');
  lines.push('');
  lines.push('| Package | Views | Modals | Endpoints | UI Actions | Overall |');
  lines.push('| --- | ---: | ---: | ---: | ---: | ---: |');
  for (const p of report.by_package) {
    lines.push(
      `| \`${escMd(p.package)}\` | ${fmtStat(p.views)} | ${fmtStat(p.modals)} | ${fmtStat(p.endpoints)} | ${fmtStat(p.actions)} | ${fmtStat(p.overall)} |`,
    );
  }
  lines.push('');
  lines.push('## Ranked Coverage Holes');
  lines.push('');
  if (report.holes.length === 0) {
    lines.push('Zero uncovered holes detected.');
    lines.push('');
    return lines.join('\n');
  }
  const limit = maxHoles > 0 ? Math.min(maxHoles, report.holes.length) : report.holes.length;
  if (limit < report.holes.length) {
    lines.push(
      `Showing top **${limit}** of **${report.holes.length}** uncovered holes (full list in \`coverage.json\`; pass \`--max-holes 0\` for all).`,
    );
    lines.push('');
  }
  lines.push('| Pri | Kind | Package | Label | Location | ID | Suggested Test |');
  lines.push('| --- | --- | --- | --- | --- | --- | --- |');
  for (let i = 0; i < limit; i += 1) {
    const h = report.holes[i]!;
    lines.push(
      `| ${h.priority} | ${h.kind}/${h.subtype} | \`${escMd(h.package)}\` | ${escMd(h.label).slice(0, 60)} | \`${h.file}:${h.line}\` | \`${escMd(h.id)}\` | \`${h.suggested_test}\` |`,
    );
  }
  lines.push('');
  return lines.join('\n');
}

function describeCheck(it: CoverageItem): string {
  const prefix = it.status === 'uncovered' ? 'Add test & verify' : 'Re-verify';
  if (it.kind === 'view') {
    return `${prefix} ${it.subtype} "${it.label}" mounts cleanly on desktop & mobile with zero console/HTTP errors.`;
  }
  if (it.kind === 'modal') {
    return `${prefix} ${it.subtype} "${it.label}" opens, completes/cancels, closes on Escape/outside click, and restores focus.`;
  }
  if (it.kind === 'endpoint') {
    return `${prefix} ${it.label} happy path, auth/validation error path, and response contract.`;
  }
  if (it.subtype === 'command' || it.subtype === 'shortcut') {
    return `${prefix} ${it.subtype} "${it.label}" executes cleanly and respects focus/disabled guards.`;
  }
  return `${prefix} ${it.subtype} "${it.label}" interaction, keyboard/touch parity, and error/rollback behavior.`;
}

/** Builds a concise agent-ready verification checklist (JSON + Markdown). */
export function buildChecklist(
  report: CoverageReport,
  mode: 'holes' | 'affected',
): ChecklistReport {
  const source =
    mode === 'affected'
      ? [...report.items].sort(
          (a, b) =>
            (a.status === b.status ? 0 : a.status === 'uncovered' ? -1 : 1) ||
            PRIORITY_ORDER[a.priority] - PRIORITY_ORDER[b.priority] ||
            cmpStr(a.package, b.package) ||
            cmpStr(a.file, b.file) ||
            a.line - b.line ||
            cmpStr(a.id, b.id),
        )
      : report.holes;
  return {
    schema_version: MAP_SCHEMA_VERSION,
    scope: report.scope,
    mode,
    total: source.length,
    items: source.map((it) => ({
      id: it.id,
      priority: it.priority,
      status: it.status,
      kind: it.kind,
      subtype: it.subtype,
      package: it.package,
      location: `${it.file}:${it.line}`,
      label: it.label,
      suggested_test: it.suggested_test,
      check: describeCheck(it),
    })),
  };
}

/** Formats a verification checklist as concise Markdown checkboxes. */
export function formatChecklistMarkdown(
  checklist: ChecklistReport,
  maxItems = 200,
): string {
  const lines: string[] = [];
  lines.push(`# Verification Checklist (\`${checklist.scope}\`, mode: \`${checklist.mode}\`)`);
  lines.push('');
  lines.push(`Total items: **${checklist.total}**`);
  lines.push('');
  if (checklist.items.length === 0) {
    lines.push('Nothing to check.');
    lines.push('');
    return lines.join('\n');
  }
  const limit = maxItems > 0 ? Math.min(maxItems, checklist.items.length) : checklist.items.length;
  if (limit < checklist.items.length) {
    lines.push(
      `Showing first **${limit}** of **${checklist.items.length}** items (full list in \`checklist.json\`).`,
    );
    lines.push('');
  }
  for (let i = 0; i < limit; i += 1) {
    const it = checklist.items[i]!;
    const badge = it.status === 'uncovered' ? 'HOLE' : 'COVERED';
    lines.push(
      `- [ ] **[${it.priority} · ${badge}]** \`${it.id}\` (\`${it.location}\` → \`${it.suggested_test}\`) — ${escMd(it.check)}`,
    );
  }
  lines.push('');
  return lines.join('\n');
}
