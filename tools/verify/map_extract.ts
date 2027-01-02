// Deterministic, zero-dependency static surface extractor for Impromptu and
// external TypeScript/JavaScript/Rust projects.
//
// Extracts directly from code (code stays the source of truth):
//   1. Views (plugin.toml [[ui.pages]], aliases, aux_views, detail widgets,
//      [[ui.views]], [[ui.blocks]], workbench *_PAGE_ID routes, <imp-tabs>,
//      tab registries, and role="tab"/"tablist" sites).
//   2. Modals & overlays (<imp-modal>, <imp-dialog>, <imp-confirm-gate>,
//      confirmGate(), <dialog>, <imp-drawer>, <imp-sheet>, <imp-popover>,
//      <imp-menu>, and role="dialog"|"alertdialog"|"menu").
//   3. HTTP & RPC endpoints (Rust axum .route/.route_service/.nest with const
//      resolution and chained verbs, .rpc_method/.rpc_stream_method/
//      .rpc_notify_method, METHOD_*/RPC_* constants, and plugin.toml [[tools]]).
//   4. UI user actions (interactive controls via real TypeScript Compiler API
//      AST including auto-detected local DOM wrapper factories, JSX, and HTML
//      template literals, standalone event bindings, registerCommand calls,
//      and plugin.toml [[ui.commands]] / [[ui.shortcuts]]).
//
// Runtime: Node.js >= 22.18 (native erasable TypeScript; zero enum, namespace,
// or parameter properties). Zero timestamps for byte-identical output.

import {spawnSync} from 'node:child_process';
import {
  existsSync,
  lstatSync,
  readdirSync,
  readFileSync,
  realpathSync,
  statSync,
} from 'node:fs';
import {createRequire} from 'node:module';
import {
  basename,
  delimiter,
  dirname,
  extname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from 'node:path';

/** Schema version emitted in map.json, coverage.json, and checklist.json. */
export const MAP_SCHEMA_VERSION = 1;

/** Top-level surface dimension extracted from code. */
export type SurfaceKind = 'view' | 'modal' | 'endpoint' | 'action';

/** Specific category of an extracted view, route, block, or tab. */
export type ViewSubtype =
  | 'page'
  | 'detail_view'
  | 'alias'
  | 'aux_view'
  | 'declarative_view'
  | 'block'
  | 'route'
  | 'tab_bar'
  | 'tab';

/** Specific category of an extracted modal or overlay. */
export type ModalSubtype =
  | 'modal'
  | 'dialog'
  | 'confirm_gate'
  | 'drawer'
  | 'sheet'
  | 'popover'
  | 'menu';

/** Specific category of an extracted HTTP, RPC, or plugin tool endpoint. */
export type EndpointSubtype = 'http' | 'rpc' | 'tool';

/** Specific category of an extracted UI user action. */
export type ActionSubtype = 'control' | 'event_binding' | 'command' | 'shortcut';

/** Stable DOM selectors and attributes observed on an extracted UI element. */
export interface ElementSelectors {
  readonly id?: string;
  readonly testid?: string;
  readonly imp_id?: string;
  readonly action?: string;
  readonly part?: string;
  readonly command?: string;
  readonly tab_id?: string;
  readonly name?: string;
  readonly aria_label?: string;
  readonly role?: string;
  readonly classes?: readonly string[];
  readonly href?: string;
}

/** Common provenance and identity fields shared by all surface entries. */
export interface SurfaceBase {
  readonly id: string;
  readonly kind: SurfaceKind;
  readonly package: string;
  readonly file: string;
  readonly line: number;
  readonly label: string;
  readonly scope?: string;
  readonly view?: string;
  readonly mirrors?: readonly string[];
  readonly also_at?: readonly string[];
  readonly live_verified?: boolean;
  readonly live_views?: readonly string[];
}

/** Extracted view, page, route alias, aux view, block, tab bar, or tab. */
export interface ViewEntry extends SurfaceBase {
  readonly kind: 'view';
  readonly subtype: ViewSubtype;
  readonly name: string;
  readonly plugin?: string;
  readonly mode?: string;
  readonly route?: string;
  readonly parent_page?: string;
  readonly widget?: string;
  readonly tabs?: readonly string[];
  readonly selectors?: ElementSelectors;
}

/** Extracted modal, dialog, confirm gate, drawer, sheet, popover, or menu. */
export interface ModalEntry extends SurfaceBase {
  readonly kind: 'modal';
  readonly subtype: ModalSubtype;
  readonly tag: string;
  readonly explicit_label?: boolean;
  readonly selectors?: ElementSelectors;
}

/** Extracted HTTP route, Store/plugin RPC method, or manifest tool endpoint. */
export interface EndpointEntry extends SurfaceBase {
  readonly kind: 'endpoint';
  readonly subtype: EndpointSubtype;
  readonly method: string;
  readonly path: string;
  readonly handler?: string;
  readonly rpc_kind?: 'unary' | 'stream' | 'notify' | 'const';
  readonly const_names?: readonly string[];
  readonly door?: string;
  readonly dynamic_path?: boolean;
}

/** Extracted interactive UI control, event binding, command, or shortcut. */
export interface ActionEntry extends SurfaceBase {
  readonly kind: 'action';
  readonly subtype: ActionSubtype;
  readonly tag?: string;
  readonly action_name?: string;
  /** Every literal `data-action` value a stateful control can carry. */
  readonly action_variants?: readonly string[];
  readonly events?: readonly string[];
  readonly keys?: readonly string[];
  readonly delegated_actions?: readonly string[];
  readonly chord?: string;
  readonly door?: string;
  readonly target?: string;
  readonly explicit_label?: boolean;
  readonly selectors?: ElementSelectors;
}

/** Union of all four extracted surface entry types. */
export type SurfaceEntry = ViewEntry | ModalEntry | EndpointEntry | ActionEntry;

/** Visible or focusable element observed during a live CDP DOM crawl. */
export interface LiveDomElement {
  readonly view: string;
  readonly tag: string;
  readonly role: string;
  readonly label: string;
  readonly id: string;
  readonly testid: string;
  readonly imp_id: string;
  readonly action: string;
  readonly part: string;
  readonly aria_label: string;
  readonly href: string;
  readonly classes: readonly string[];
  readonly in_shadow_dom: boolean;
  readonly is_modal: boolean;
  readonly visible: boolean;
  readonly focusable: boolean;
  readonly matched_static_id: string | null;
}

/** Per-view element counts and mount status from a live CDP DOM crawl. */
export interface LiveViewSummary {
  readonly view: string;
  readonly mounted: boolean;
  readonly total_elements: number;
  readonly shadow_dom_elements: number;
  readonly matched_elements: number;
  readonly runtime_only_elements: number;
  readonly modals_observed: number;
  readonly error?: string;
}

/** Aggregate live CDP DOM crawl results attached to a map. */
export interface LiveCrawlReport {
  readonly mode: 'seeded' | 'imp' | 'url';
  readonly viewport: string;
  readonly views_crawled: readonly LiveViewSummary[];
  readonly total_live_elements: number;
  readonly matched_live_elements: number;
  readonly verified_static_ids: number;
  readonly runtime_only_count: number;
  readonly runtime_only: readonly LiveDomElement[];
}

/** Total entry counts per surface dimension. */
export interface SurfaceCounts {
  readonly views: number;
  readonly modals: number;
  readonly endpoints: number;
  readonly actions: number;
  readonly total: number;
}

/** Deterministic, sorted map emitted as map.json. */
export interface MapReport {
  readonly schema_version: number;
  readonly scope: string;
  readonly counts: SurfaceCounts;
  readonly views: readonly ViewEntry[];
  readonly modals: readonly ModalEntry[];
  readonly endpoints: readonly EndpointEntry[];
  readonly actions: readonly ActionEntry[];
  readonly live?: LiveCrawlReport;
}

/** Inline Rust #[cfg(test)] or #[test] source slice extracted for coverage. */
export interface InlineRustTestBlock {
  readonly file: string;
  readonly package: string;
  readonly content: string;
}

/** Options controlling static surface extraction. */
export interface ExtractOptions {
  readonly repoRoot: string;
  readonly scope?: string;
  readonly tscPath?: string;
  readonly ts?: TsCompilerApi;
}

/** Extracted map plus internal metadata for coverage and --affected. */
export interface ExtractResult {
  readonly map: MapReport;
  readonly effectiveRoot: string;
  readonly isExternalScope: boolean;
  readonly scopeRel: string;
  readonly inlineRustTests: readonly InlineRustTestBlock[];
  readonly importsByFile: ReadonlyMap<string, readonly string[]>;
}

/** Minimal structural view of the TypeScript Compiler API (zero npm deps). */
export interface TsNode {
  readonly kind: number;
  readonly pos: number;
  readonly end: number;
  readonly parent?: TsNode;
  readonly text?: string;
  readonly rawText?: string;
  readonly name?: TsNode;
  readonly propertyName?: TsNode;
  readonly expression?: TsNode;
  readonly left?: TsNode;
  readonly right?: TsNode;
  readonly operatorToken?: TsNode;
  readonly initializer?: TsNode;
  readonly arguments?: readonly TsNode[];
  readonly argumentExpression?: TsNode;
  readonly parameters?: readonly TsNode[];
  readonly body?: TsNode;
  readonly statements?: readonly TsNode[];
  readonly declarationList?: {readonly declarations: readonly TsNode[]};
  readonly declarations?: readonly TsNode[];
  readonly properties?: readonly TsNode[];
  readonly elements?: readonly TsNode[];
  readonly tag?: TsNode;
  readonly tagName?: TsNode;
  readonly template?: TsNode;
  readonly head?: TsNode;
  readonly templateSpans?: readonly TsNode[];
  readonly literal?: TsNode;
  readonly openingElement?: TsNode;
  readonly attributes?: {readonly properties: readonly TsNode[]};
  readonly children?: readonly TsNode[];
  readonly moduleSpecifier?: TsNode;
  readonly modifiers?: readonly TsNode[];
  readonly type?: TsNode;
  readonly whenTrue?: TsNode;
  readonly whenFalse?: TsNode;
  readonly condition?: TsNode;
  readonly caseBlock?: {readonly clauses: readonly TsNode[]};
  getStart(sourceFile?: TsSourceFile): number;
}

/** Minimal structural view of a parsed TypeScript SourceFile. */
export interface TsSourceFile extends TsNode {
  readonly fileName: string;
  getLineAndCharacterOfPosition(pos: number): {line: number; character: number};
}

/** Minimal structural subset of the TypeScript Compiler API module. */
export interface TsCompilerApi {
  readonly SyntaxKind: Record<string, number>;
  readonly ScriptTarget: {readonly Latest: number};
  readonly ScriptKind: {
    readonly TS: number;
    readonly TSX: number;
    readonly JS: number;
    readonly JSX: number;
  };
  createSourceFile(
    fileName: string,
    sourceText: string,
    languageVersion: number,
    setParentNodes?: boolean,
    scriptKind?: number,
  ): TsSourceFile;
  forEachChild(node: TsNode, cb: (child: TsNode) => void): void;
}

/** Locale-independent ASCII/UTF-16 code-unit comparator. */
export function cmpStr(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Converts a platform-native file path to forward-slash POSIX form. */
export function toPosix(p: string): string {
  return sep === '/' ? p : p.split(sep).join('/');
}

/** Normalizes arbitrary text into a bounded lowercase identifier slug. */
export function slugify(raw: string, fallback = 'item'): string {
  const s = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._/-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);
  return s || fallback;
}

const SKIP_STACK_DIRS = new Set([
  'agent',
  'agents',
  'clients',
  'core',
  'imp',
  'packages',
  'state',
  'ui',
  'eval',
  'specs',
  'tools',
  'verifiers',
  'scripts',
  'docs',
  'skills',
  'target',
  'node_modules',
]);

const IGNORED_WALK_DIRS = new Set([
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

function findOnPath(bin: string): string {
  for (const dir of (process.env['PATH'] ?? '').split(delimiter)) {
    if (!dir) continue;
    const cand = join(dir, bin);
    if (existsSync(cand)) return cand;
  }
  return '';
}

/**
 * Detects optional downstream stack directories without hardcoding vendor
 * names (matches clients/web/scripts/build_frontend.sh).
 */
export function isDownstreamStackDir(repoRoot: string, name: string): boolean {
  if (SKIP_STACK_DIRS.has(name) || name.startsWith('.')) return false;
  const sdir = join(repoRoot, name);
  let st;
  try {
    st = lstatSync(sdir);
  } catch {
    return false;
  }
  if (!st.isDirectory() || st.isSymbolicLink()) return false;
  return (
    existsSync(join(sdir, 'plugins')) ||
    existsSync(join(sdir, 'verifiers', 'arch_ratchet.toml'))
  );
}

/** Resolves a `tsc` path via explicit arg, TSC_BIN, PATH, or stack helper. */
export function discoverTscPath(repoRoot: string, explicit?: string): string {
  const chosen = explicit?.trim() || process.env['TSC_BIN']?.trim() || '';
  if (chosen) {
    return chosen.includes('/') ? chosen : findOnPath(chosen);
  }
  const onPath = findOnPath('tsc');
  if (onPath) return onPath;
  if (existsSync(repoRoot)) {
    const names = readdirSync(repoRoot).sort(cmpStr);
    for (const name of names) {
      if (!isDownstreamStackDir(repoRoot, name)) continue;
      const helper = join(repoRoot, name, 'deploy', 'frontend_toolchain.sh');
      if (!existsSync(helper)) continue;
      const res = spawnSync(helper, ['--root', repoRoot], {
        encoding: 'utf8',
        timeout: 10_000,
      });
      if (res.status !== 0 || !res.stdout) continue;
      for (const rawLine of res.stdout.split(/\r?\n/)) {
        if (rawLine.startsWith('TSC_BIN=')) {
          const val = rawLine.slice('TSC_BIN='.length).trim();
          if (val.startsWith('/') && existsSync(val)) return val;
        }
      }
    }
  }
  return '';
}

/** Loads the TypeScript Compiler API from an already-installed `tsc`. */
export function loadTypeScript(
  repoRoot: string,
  tscPath?: string,
): TsCompilerApi {
  const resolved = discoverTscPath(repoRoot, tscPath);
  const candidates: string[] = [];
  if (resolved) {
    const dirs: string[] = [dirname(resolve(resolved))];
    if (existsSync(resolved)) {
      const realDir = dirname(realpathSync(resolved));
      if (!dirs.includes(realDir)) dirs.unshift(realDir);
    }
    for (const dir of dirs) {
      candidates.push(
        resolve(dir, '..', 'lib', 'typescript.js'),
        resolve(dir, 'typescript.js'),
        resolve(dir, '..', 'typescript', 'lib', 'typescript.js'),
        resolve(dir, '..', 'lib', 'node_modules', 'typescript', 'lib', 'typescript.js'),
      );
    }
  }
  const req = createRequire(import.meta.url);
  for (const cand of candidates) {
    if (existsSync(cand)) {
      return req(cand) as TsCompilerApi;
    }
  }
  for (const base of [repoRoot, process.cwd()]) {
    try {
      const baseReq = createRequire(resolve(base, 'package.json'));
      return baseReq('typescript') as TsCompilerApi;
    } catch {
      // Try next resolution root.
    }
  }
  throw new Error(
    `Unable to resolve TypeScript compiler library (set TSC_BIN or pass --tsc; tried '${resolved}')`,
  );
}

/** Infers whether `root` uses the Impromptu workspace layout. */
export function isImpromptuLayout(root: string): boolean {
  return (
    existsSync(join(root, 'packages')) &&
    existsSync(join(root, 'clients', 'web')) &&
    existsSync(join(root, 'core'))
  );
}

/** Derives a canonical owning package name from a repo-relative POSIX path. */
export function inferPackage(relPath: string, isImpromptu: boolean): string {
  const parts = relPath.split('/').filter(Boolean);
  if (parts.length === 0) return 'root';
  if (isImpromptu) {
    if (parts[0] === 'packages' && parts[1]) return parts[1];
    if (parts[0] === 'state' && parts[1]) return `state/${parts[1]}`;
    if (parts[0] === 'clients' && parts[1]) return `clients/${parts[1]}`;
    if (parts[0] === 'agent') return 'agent';
    if (parts[0] === 'core') return 'core';
    if (parts[0] === 'imp') return 'imp';
    if (parts[0] === 'tools' && parts[1]) return `tools/${parts[1]}`;
    return parts[0]!;
  }
  if (parts[0] === 'packages' && parts[1]) return parts[1];
  if (parts.length >= 2 && parts[0] !== 'src' && parts[0] !== 'ui' && parts[0] !== 'tests') {
    return parts[0]!;
  }
  return 'root';
}

/** Returns true when a repo-relative POSIX path belongs to a test file. */
export function isTestFilePath(relPath: string): boolean {
  const parts = relPath.split('/');
  if (parts.includes('tests') || parts.includes('__tests__') || parts.includes('test')) {
    return true;
  }
  const base = parts[parts.length - 1] ?? '';
  return (
    /\.(test|spec)\.(ts|tsx|js|jsx|mjs|cjs)$/.test(base) ||
    /_test\.(rs|py)$/.test(base) ||
    /^test_.*\.py$/.test(base)
  );
}

// ---------------------------------------------------------------------------
// 1. Line-tracking TOML manifest parser (plugin.toml)
// ---------------------------------------------------------------------------

interface TomlSection {
  readonly header: string;
  readonly isArray: boolean;
  readonly line: number;
  readonly fields: Map<string, string | string[]>;
  readonly fieldLines: Map<string, number>;
}

function unescapeTomlBasic(raw: string): string {
  return raw.replace(/\\([btnfr"\\])/g, (_m, ch: string) => {
    switch (ch) {
      case 'b':
        return '\b';
      case 't':
        return '\t';
      case 'n':
        return '\n';
      case 'f':
        return '\f';
      case 'r':
        return '\r';
      case '"':
        return '"';
      case '\\':
        return '\\';
      default:
        return ch;
    }
  });
}

function parseTomlStringAt(
  src: string,
  start: number,
): {value: string; end: number} | null {
  if (src.startsWith('"""', start)) {
    let i = start + 3;
    if (src[i] === '\r' && src[i + 1] === '\n') i += 2;
    else if (src[i] === '\n') i += 1;
    const bodyStart = i;
    while (i < src.length) {
      if (src[i] === '\\') {
        i += 2;
        continue;
      }
      if (src.startsWith('"""', i)) {
        return {value: unescapeTomlBasic(src.slice(bodyStart, i)), end: i + 3};
      }
      i += 1;
    }
    return null;
  }
  if (src.startsWith("'''", start)) {
    let i = start + 3;
    if (src[i] === '\r' && src[i + 1] === '\n') i += 2;
    else if (src[i] === '\n') i += 1;
    const close = src.indexOf("'''", i);
    if (close < 0) return null;
    return {value: src.slice(i, close), end: close + 3};
  }
  if (src[start] === '"') {
    let i = start + 1;
    while (i < src.length && src[i] !== '\n') {
      if (src[i] === '\\') {
        i += 2;
        continue;
      }
      if (src[i] === '"') {
        return {value: unescapeTomlBasic(src.slice(start + 1, i)), end: i + 1};
      }
      i += 1;
    }
    return null;
  }
  if (src[start] === "'") {
    const close = src.indexOf("'", start + 1);
    const nl = src.indexOf('\n', start + 1);
    if (close < 0 || (nl >= 0 && nl < close)) return null;
    return {value: src.slice(start + 1, close), end: close + 1};
  }
  return null;
}

function skipTomlWsAndComments(src: string, pos: number): number {
  let i = pos;
  while (i < src.length) {
    const ch = src[i]!;
    if (ch === ' ' || ch === '\t' || ch === '\r' || ch === '\n') {
      i += 1;
    } else if (ch === '#') {
      while (i < src.length && src[i] !== '\n') i += 1;
    } else {
      break;
    }
  }
  return i;
}

function parseTomlValue(
  src: string,
  start: number,
): {value: string | string[]; end: number} {
  let i = start;
  while (i < src.length && (src[i] === ' ' || src[i] === '\t')) i += 1;
  const str = parseTomlStringAt(src, i);
  if (str) return str;
  if (src[i] === '[') {
    i += 1;
    const items: string[] = [];
    while (i < src.length) {
      i = skipTomlWsAndComments(src, i);
      if (i >= src.length || src[i] === ']') {
        return {value: items, end: Math.min(i + 1, src.length)};
      }
      const elem = parseTomlValue(src, i);
      if (typeof elem.value === 'string' && elem.value.length > 0) {
        items.push(elem.value);
      }
      i = elem.end;
      i = skipTomlWsAndComments(src, i);
      if (src[i] === ',') i += 1;
      else if (src[i] !== ']') i += 1;
    }
    return {value: items, end: i};
  }
  if (src[i] === '{') {
    const begin = i;
    let depth = 0;
    while (i < src.length) {
      const s = parseTomlStringAt(src, i);
      if (s) {
        i = s.end;
        continue;
      }
      if (src[i] === '{') depth += 1;
      else if (src[i] === '}') {
        depth -= 1;
        if (depth === 0) return {value: src.slice(begin, i + 1), end: i + 1};
      } else if (src[i] === '#') {
        while (i < src.length && src[i] !== '\n') i += 1;
        continue;
      }
      i += 1;
    }
    return {value: src.slice(begin, i), end: i};
  }
  const begin = i;
  while (
    i < src.length &&
    src[i] !== '\n' &&
    src[i] !== '\r' &&
    src[i] !== '#' &&
    src[i] !== ',' &&
    src[i] !== ']' &&
    src[i] !== '}'
  ) {
    i += 1;
  }
  return {value: src.slice(begin, i).trim(), end: i};
}

function countNewlines(src: string, from: number, to: number): number {
  let n = 0;
  for (let i = from; i < to; i += 1) {
    if (src.charCodeAt(i) === 10) n += 1;
  }
  return n;
}

/** Parses TOML into ordered sections preserving exact 1-based line numbers. */
export function parseTomlSections(src: string): TomlSection[] {
  const sections: TomlSection[] = [];
  let current: TomlSection = {
    header: '',
    isArray: false,
    line: 1,
    fields: new Map(),
    fieldLines: new Map(),
  };
  sections.push(current);

  let i = 0;
  let line = 1;
  const advance = (next: number): void => {
    line += countNewlines(src, i, next);
    i = next;
  };

  while (i < src.length) {
    advance(skipTomlWsAndComments(src, i));
    if (i >= src.length) break;
    if (src[i] === '[') {
      const isArray = src[i + 1] === '[';
      const startLine = line;
      let j = i + (isArray ? 2 : 1);
      const headerStart = j;
      while (j < src.length && src[j] !== '\n') {
        const s = parseTomlStringAt(src, j);
        if (s) {
          j = s.end;
          continue;
        }
        if (isArray ? src.startsWith(']]', j) : src[j] === ']') break;
        j += 1;
      }
      const header = src.slice(headerStart, j).trim();
      current = {
        header,
        isArray,
        line: startLine,
        fields: new Map(),
        fieldLines: new Map(),
      };
      sections.push(current);
      const nl = src.indexOf('\n', j);
      advance(nl < 0 ? src.length : nl + 1);
      continue;
    }

    const keyLine = line;
    let j = i;
    let key = '';
    const qKey = parseTomlStringAt(src, j);
    if (qKey) {
      key = qKey.value;
      j = qKey.end;
    } else {
      while (j < src.length && src[j] !== '=' && src[j] !== '\n') j += 1;
      key = src.slice(i, j).trim();
    }
    while (j < src.length && (src[j] === ' ' || src[j] === '\t')) j += 1;
    if (src[j] !== '=') {
      const nl = src.indexOf('\n', j);
      advance(nl < 0 ? src.length : nl + 1);
      continue;
    }
    const parsed = parseTomlValue(src, j + 1);
    if (key) {
      current.fields.set(key, parsed.value);
      current.fieldLines.set(key, keyLine);
    }
    const nl = src.indexOf('\n', parsed.end);
    advance(nl < 0 ? src.length : nl + 1);
  }
  return sections;
}

function getStr(sec: TomlSection, key: string): string {
  const v = sec.fields.get(key);
  return typeof v === 'string' ? v : '';
}

function parseInlineParams(raw: string): string {
  const inner = raw.trim().replace(/^\{/, '').replace(/\}$/, '').trim();
  if (!inner) return '';
  const pairs: string[] = [];
  for (const part of inner.split(',')) {
    const eq = part.indexOf('=');
    if (eq < 0) continue;
    const k = part.slice(0, eq).trim();
    const v = part.slice(eq + 1).trim().replace(/^['"]|['"]$/g, '');
    if (k && v) pairs.push(`${k}=${v}`);
  }
  return pairs.join('&');
}

interface ManifestExtract {
  readonly views: ViewEntry[];
  readonly endpoints: EndpointEntry[];
  readonly actions: ActionEntry[];
}

/** Extracts views, tool endpoints, commands, and shortcuts from one plugin.toml. */
export function extractFromPluginToml(
  relPath: string,
  pkg: string,
  src: string,
): ManifestExtract {
  const sections = parseTomlSections(src);
  const rootSec = sections[0];
  const pluginName = (rootSec ? getStr(rootSec, 'name') : '') || pkg;
  const views: ViewEntry[] = [];
  const endpoints: EndpointEntry[] = [];
  const actions: ActionEntry[] = [];
  let currentPageId = '';

  for (const sec of sections) {
    if (!sec.isArray) continue;
    if (sec.header === 'ui.pages') {
      const pageId = getStr(sec, 'id');
      if (!pageId) continue;
      currentPageId = pageId;
      const title = getStr(sec, 'title') || pageId;
      const mode = getStr(sec, 'mode') || 'module';
      const widget = getStr(sec, 'widget') || undefined;
      views.push({
        id: `view:page:${pkg}:${pageId}`,
        kind: 'view',
        subtype: 'page',
        package: pkg,
        file: relPath,
        line: sec.line,
        name: pageId,
        label: title,
        plugin: pluginName,
        mode,
        route: `?view=${pageId}`,
        view: pageId,
        ...(widget ? {widget} : {}),
      });
      const detailWidget = getStr(sec, 'detail_widget');
      if (detailWidget) {
        const detailTitle = getStr(sec, 'detail_title') || detailWidget;
        const detailParam = getStr(sec, 'detail_param');
        views.push({
          id: `view:detail:${pkg}:${pageId}:${detailWidget}`,
          kind: 'view',
          subtype: 'detail_view',
          package: pkg,
          file: relPath,
          line: sec.fieldLines.get('detail_widget') ?? sec.line,
          name: detailWidget,
          label: `${title}: ${detailTitle}`,
          plugin: pluginName,
          parent_page: pageId,
          view: pageId,
          widget: detailWidget,
          route: detailParam
            ? `?view=${pageId}&${detailParam}=<id>`
            : `?view=${pageId}`,
        });
      }
    } else if (sec.header === 'ui.pages.aliases' && currentPageId) {
      const aliasId = getStr(sec, 'id');
      if (!aliasId) continue;
      const title = getStr(sec, 'title') || aliasId;
      const qs = parseInlineParams(getStr(sec, 'params'));
      views.push({
        id: `view:alias:${pkg}:${currentPageId}:${aliasId}`,
        kind: 'view',
        subtype: 'alias',
        package: pkg,
        file: relPath,
        line: sec.line,
        name: aliasId,
        label: title,
        plugin: pluginName,
        parent_page: currentPageId,
        view: currentPageId,
        route: qs ? `?view=${aliasId} (-> ?view=${currentPageId}&${qs})` : `?view=${aliasId}`,
      });
    } else if (sec.header === 'ui.pages.aux_views' && currentPageId) {
      const auxId = getStr(sec, 'id');
      if (!auxId) continue;
      const title = getStr(sec, 'title') || auxId;
      const block = getStr(sec, 'block') || undefined;
      views.push({
        id: `view:aux:${pkg}:${currentPageId}:${auxId}`,
        kind: 'view',
        subtype: 'aux_view',
        package: pkg,
        file: relPath,
        line: sec.line,
        name: auxId,
        label: `${currentPageId}/${auxId} (${title})`,
        plugin: pluginName,
        parent_page: currentPageId,
        view: currentPageId,
        ...(block ? {widget: block} : {}),
      });
    } else if (sec.header === 'ui.views') {
      const viewId = getStr(sec, 'id');
      if (!viewId) continue;
      const title = getStr(sec, 'title') || viewId;
      const page = getStr(sec, 'page') || undefined;
      views.push({
        id: `view:decl:${pkg}:${viewId}`,
        kind: 'view',
        subtype: 'declarative_view',
        package: pkg,
        file: relPath,
        line: sec.line,
        name: viewId,
        label: title,
        plugin: pluginName,
        ...(page ? {parent_page: page, view: page, route: `?view=${page}`} : {}),
      });
    } else if (sec.header === 'ui.blocks') {
      const blockKind = getStr(sec, 'kind');
      if (!blockKind) continue;
      const title = getStr(sec, 'title') || blockKind;
      views.push({
        id: `view:block:${pkg}:${blockKind}`,
        kind: 'view',
        subtype: 'block',
        package: pkg,
        file: relPath,
        line: sec.line,
        name: blockKind,
        label: title,
        plugin: pluginName,
        widget: blockKind,
      });
    } else if (sec.header === 'ui.commands') {
      const cmdId = getStr(sec, 'id');
      if (!cmdId) continue;
      const title = getStr(sec, 'title') || cmdId;
      const door = getStr(sec, 'door') || undefined;
      const target = getStr(sec, 'target') || undefined;
      actions.push({
        id: `action:command:${pkg}:${cmdId}`,
        kind: 'action',
        subtype: 'command',
        package: pkg,
        file: relPath,
        line: sec.line,
        label: title,
        action_name: cmdId,
        ...(door ? {door} : {}),
        ...(target ? {target} : {}),
      });
    } else if (sec.header === 'ui.shortcuts') {
      const cmdId = getStr(sec, 'command');
      const chord = getStr(sec, 'chord');
      if (!cmdId) continue;
      const title = getStr(sec, 'title') || cmdId;
      const door = getStr(sec, 'door') || undefined;
      actions.push({
        id: `action:shortcut:${pkg}:${cmdId}:${slugify(chord || 'default')}`,
        kind: 'action',
        subtype: 'shortcut',
        package: pkg,
        file: relPath,
        line: sec.line,
        label: title,
        action_name: cmdId,
        ...(chord ? {chord} : {}),
        ...(door ? {door} : {}),
      });
    } else if (sec.header === 'tools') {
      const toolName = getStr(sec, 'name');
      if (!toolName) continue;
      const door = getStr(sec, 'door') || undefined;
      endpoints.push({
        id: `endpoint:tool:${pkg}:${toolName}`,
        kind: 'endpoint',
        subtype: 'tool',
        package: pkg,
        file: relPath,
        line: sec.line,
        label: `TOOL ${toolName}`,
        method: 'TOOL',
        path: toolName,
        ...(door ? {door} : {}),
      });
    } else if (!sec.header.startsWith('ui.pages.')) {
      currentPageId = '';
    }
  }
  return {views, endpoints, actions};
}

// ---------------------------------------------------------------------------
// 2. TypeScript / TSX / JS / JSX AST extractor (real TS Compiler API)
// ---------------------------------------------------------------------------

const MODAL_TAGS = new Map<string, ModalSubtype>([
  ['imp-modal', 'modal'],
  ['imp-dialog', 'dialog'],
  ['dialog', 'dialog'],
  ['imp-confirm-gate', 'confirm_gate'],
  ['imp-drawer', 'drawer'],
  ['imp-sheet', 'sheet'],
  ['imp-popover', 'popover'],
  ['imp-menu', 'menu'],
]);

const MODAL_ROLES = new Map<string, ModalSubtype>([
  ['dialog', 'dialog'],
  ['alertdialog', 'dialog'],
  ['menu', 'menu'],
]);

const INTERACTIVE_TAGS = new Set([
  'imp-button',
  'button',
  'imp-input',
  'input',
  'imp-textarea',
  'textarea',
  'imp-select',
  'select',
  'imp-switch',
  'imp-checkbox',
  'imp-disclosure',
  'details',
  'summary',
  'imp-tabs',
  'imp-chip',
  'imp-filter-box',
  'imp-composer',
  'imp-omnibox',
  'imp-voice-recorder',
  'a',
]);

const INTERACTIVE_ROLES = new Set([
  'button',
  'switch',
  'checkbox',
  'menuitem',
  'menuitemcheckbox',
  'menuitemradio',
  'link',
  'tab',
  'combobox',
  'slider',
  'radio',
]);

const ACTION_EVENTS = new Set([
  'click',
  'dblclick',
  'submit',
  'change',
  'input',
  'keydown',
  'contextmenu',
  'imp-action',
  'imp-change',
  'imp-input',
  'imp-select',
  'imp-submit',
  'imp-confirm',
  'imp-cancel',
  'imp-toggle',
  'imp-tab-change',
  'imp-close',
  'imp-open',
]);

const CTOR_TO_TAG = new Map<string, string>([
  ['ImpModal', 'imp-modal'],
  ['ImpDialog', 'imp-dialog'],
  ['ImpConfirmGate', 'imp-confirm-gate'],
  ['ImpDrawer', 'imp-drawer'],
  ['ImpSheet', 'imp-sheet'],
  ['ImpPopover', 'imp-popover'],
  ['ImpMenu', 'imp-menu'],
  ['ImpButton', 'imp-button'],
  ['ImpInput', 'imp-input'],
  ['ImpTextarea', 'imp-textarea'],
  ['ImpSelect', 'imp-select'],
  ['ImpSwitch', 'imp-switch'],
  ['ImpCheckbox', 'imp-checkbox'],
  ['ImpTabs', 'imp-tabs'],
  ['ImpChip', 'imp-chip'],
  ['ImpFilterBox', 'imp-filter-box'],
  ['ImpComposer', 'imp-composer'],
  ['ImpOmnibox', 'imp-omnibox'],
]);

const GENERIC_HELPER_NAMES = new Set(['el', 'h', 'mk', 'mkEl', 'makeEl', 'createEl']);

/** Serializable DOM-factory signature shared across importing files. */
export interface WrapperSpec {
  readonly name: string;
  readonly node?: TsNode;
  readonly fixedTag?: string;
  readonly tagParam?: number;
  readonly labelParam?: number;
  readonly actionParam?: number;
  readonly partParam?: number;
  readonly classParam?: number;
  readonly titleParam?: number;
  readonly testidParam?: number;
  readonly optsParam?: number;
  /** Element built inside the factory; call sites inherit its fixed selectors. */
  template?: MutableElement;
  callCount: number;
}

/** Function whose positional parameter becomes a control's `data-action`. */
export interface ActionSinkSpec {
  readonly name: string;
  readonly actionParam: number;
  readonly labelParam?: number;
}

/** Factories visible to one file through its relative/`@imp` imports. */
export interface ImportedFactories {
  readonly wrappers: ReadonlyMap<string, WrapperSpec>;
  readonly sinks: ReadonlyMap<string, ActionSinkSpec>;
}

interface TabDef {
  readonly id: string;
  readonly label: string;
  readonly line: number;
}

interface MutableElement {
  factory?: WrapperSpec;
  readonly tag: string;
  readonly line: number;
  readonly col: number;
  readonly scope: string;
  readonly insideFixedWrapper?: WrapperSpec;
  id?: string;
  testid?: string;
  impId?: string;
  action?: string;
  part?: string;
  command?: string;
  tabId?: string;
  name?: string;
  type?: string;
  ariaLabel?: string;
  role?: string;
  href?: string;
  hasHref: boolean;
  label?: string;
  title?: string;
  placeholder?: string;
  readonly classes: Set<string>;
  readonly events: Set<string>;
  readonly keys: Set<string>;
  readonly delegatedActions: Set<string>;
  readonly actionVariants?: Set<string>;
  readonly tabs: string[];
  varName?: string;
}

interface TsExtract {
  readonly views: ViewEntry[];
  readonly modals: ModalEntry[];
  readonly actions: ActionEntry[];
  readonly imports: string[];
  readonly importedNames: ReadonlyArray<{
    readonly spec: string;
    /** Exported name to the local name it is bound to. */
    readonly names: ReadonlyMap<string, string>;
  }>;
  readonly wrappers: readonly WrapperSpec[];
  readonly sinks: readonly ActionSinkSpec[];
}

function buildSelectors(el: MutableElement): ElementSelectors | undefined {
  const classes = [...el.classes].filter(Boolean).sort(cmpStr);
  const out: {
    id?: string;
    testid?: string;
    imp_id?: string;
    action?: string;
    part?: string;
    command?: string;
    tab_id?: string;
    name?: string;
    aria_label?: string;
    role?: string;
    classes?: readonly string[];
    href?: string;
  } = {};
  if (el.id) out.id = el.id;
  if (el.testid) out.testid = el.testid;
  if (el.impId) out.imp_id = el.impId;
  if (el.action) out.action = el.action;
  if (el.part) out.part = el.part;
  if (el.command) out.command = el.command;
  if (el.tabId) out.tab_id = el.tabId;
  if (el.name) out.name = el.name;
  if (el.ariaLabel) out.aria_label = el.ariaLabel;
  if (el.role) out.role = el.role;
  if (classes.length > 0) out.classes = classes;
  if (el.href) out.href = el.href;
  return Object.keys(out).length > 0 ? out : undefined;
}

function addClasses(el: MutableElement, raw: string | undefined): void {
  if (!raw) return;
  for (const tok of raw.split(/\s+/)) {
    const t = tok.trim();
    if (t && /^[a-zA-Z0-9_-]+$/.test(t)) el.classes.add(t);
  }
}

function applyAttr(
  el: MutableElement,
  attrName: string,
  val: string | undefined,
  present: boolean,
): void {
  const k = attrName.toLowerCase();
  if (k === 'href' && present) {
    el.hasHref = true;
    if (val) el.href = val;
    return;
  }
  if (!val) return;
  switch (k) {
    case 'id':
      el.id = val;
      break;
    case 'data-testid':
      el.testid = val;
      break;
    case 'data-imp-id':
      el.impId = val;
      break;
    case 'data-action':
      el.action = val;
      break;
    case 'data-part':
      el.part = val;
      break;
    case 'data-command':
    case 'data-cmd':
      el.command = val;
      break;
    case 'data-tab-id':
      el.tabId = val;
      break;
    case 'name':
      el.name = val;
      break;
    case 'type':
      el.type = val.toLowerCase();
      break;
    case 'aria-label':
      el.ariaLabel = val;
      break;
    case 'role':
      el.role = val.toLowerCase();
      break;
    case 'label':
    case 'heading':
      if (!el.label) el.label = val;
      break;
    case 'title':
      if (!el.title) el.title = val;
      break;
    case 'placeholder':
      if (!el.placeholder) el.placeholder = val;
      break;
    case 'class':
    case 'classname':
      addClasses(el, val);
      break;
    default:
      break;
  }
}

function applyDatasetKey(el: MutableElement, key: string, val: string | undefined): void {
  if (!val) return;
  switch (key) {
    case 'testid':
      el.testid = val;
      break;
    case 'impId':
      el.impId = val;
      break;
    case 'action':
      el.action = val;
      break;
    case 'part':
      el.part = val;
      break;
    case 'command':
    case 'cmd':
      el.command = val;
      break;
    case 'tabId':
      el.tabId = val;
      break;
    default:
      break;
  }
}

function hasExplicitElementLabel(el: MutableElement): boolean {
  return Boolean(
    el.label?.trim() ||
      el.ariaLabel?.trim() ||
      el.title?.trim() ||
      el.placeholder?.trim() ||
      el.action?.trim() ||
      el.part?.trim() ||
      el.testid?.trim() ||
      el.impId?.trim() ||
      el.id?.trim() ||
      el.name?.trim(),
  );
}

function pickElementLabel(el: MutableElement): string {
  return (
    el.label?.trim() ||
    el.ariaLabel?.trim() ||
    el.title?.trim() ||
    el.placeholder?.trim() ||
    el.action?.trim() ||
    el.part?.trim() ||
    el.testid?.trim() ||
    el.impId?.trim() ||
    el.id?.trim() ||
    el.name?.trim() ||
    el.varName?.trim() ||
    el.tag
  );
}

function pickElementSlug(el: MutableElement): string {
  return slugify(
    el.impId ||
      el.testid ||
      el.action ||
      el.part ||
      el.id ||
      el.label ||
      el.ariaLabel ||
      el.title ||
      el.name ||
      el.varName ||
      el.tag,
    el.tag,
  );
}

/** Scans HTML markup inside template literals (html`...` / innerHTML). */
function extractHtmlTags(
  html: string,
  baseLine: number,
  scope: string,
  out: MutableElement[],
): void {
  let i = 0;
  let line = baseLine;
  while (i < html.length) {
    const ch = html[i]!;
    if (ch === '\n') {
      line += 1;
      i += 1;
      continue;
    }
    if (html.startsWith('<!--', i)) {
      const end = html.indexOf('-->', i + 4);
      const next = end < 0 ? html.length : end + 3;
      line += countNewlines(html, i, next);
      i = next;
      continue;
    }
    if (ch !== '<' || html[i + 1] === '/' || html[i + 1] === '!') {
      i += 1;
      continue;
    }
    const tagLine = line;
    let j = i + 1;
    while (j < html.length && /[a-zA-Z0-9_-]/.test(html[j]!)) j += 1;
    const tag = html.slice(i + 1, j).toLowerCase();
    if (!tag) {
      i += 1;
      continue;
    }
    const el: MutableElement = {
      tag,
      line: tagLine,
      col: 0,
      scope,
      hasHref: false,
      classes: new Set(),
      events: new Set(),
      keys: new Set(),
      delegatedActions: new Set(),
      tabs: [],
    };
    while (j < html.length && html[j] !== '>') {
      if (html[j] === '/' && html[j + 1] === '>') {
        j += 1;
        break;
      }
      if (/\s/.test(html[j]!)) {
        j += 1;
        continue;
      }
      const aStart = j;
      while (j < html.length && /[^\s=/>]/.test(html[j]!)) j += 1;
      const aName = html.slice(aStart, j);
      if (!aName) {
        j += 1;
        continue;
      }
      while (j < html.length && /\s/.test(html[j]!)) j += 1;
      let aVal: string | undefined;
      if (html[j] === '=') {
        j += 1;
        while (j < html.length && /\s/.test(html[j]!)) j += 1;
        const q = html[j];
        if (q === '"' || q === "'") {
          const close = html.indexOf(q, j + 1);
          if (close >= 0) {
            aVal = html.slice(j + 1, close);
            j = close + 1;
          } else {
            j = html.length;
          }
        } else {
          const vStart = j;
          while (j < html.length && /[^\s>]/.test(html[j]!)) j += 1;
          aVal = html.slice(vStart, j);
        }
      }
      if (aName.startsWith('@')) {
        const ev = aName.slice(1).toLowerCase();
        if (ACTION_EVENTS.has(ev)) el.events.add(ev);
      } else if (aName.toLowerCase().startsWith('on')) {
        const ev = aName.slice(2).toLowerCase();
        if (ACTION_EVENTS.has(ev)) el.events.add(ev);
      } else {
        applyAttr(el, aName, aVal, true);
      }
    }
    const afterTag = j < html.length ? j + 1 : html.length;
    if (
      MODAL_TAGS.has(tag) ||
      INTERACTIVE_TAGS.has(tag) ||
      (el.role && (MODAL_ROLES.has(el.role) || INTERACTIVE_ROLES.has(el.role) || el.role === 'tablist'))
    ) {
      const nextLt = html.indexOf('<', afterTag);
      if (nextLt > afterTag && !el.label) {
        const txt = html.slice(afterTag, nextLt).replace(/\s+/g, ' ').trim();
        if (txt && !txt.includes('\0') && txt.length <= 80) el.label = txt;
      }
      out.push(el);
    }
    line += countNewlines(html, i, afterTag);
    i = afterTag;
  }
}

function scriptKindFor(ts: TsCompilerApi, relPath: string): number {
  const ext = extname(relPath).toLowerCase();
  if (ext === '.tsx') return ts.ScriptKind.TSX;
  if (ext === '.jsx') return ts.ScriptKind.JSX;
  if (ext === '.js' || ext === '.mjs' || ext === '.cjs') return ts.ScriptKind.JS;
  return ts.ScriptKind.TS;
}

/** Extracts views, modals, UI actions, and relative imports from one TS/JS file. */
export function extractFromTypeScript(
  ts: TsCompilerApi,
  relPath: string,
  pkg: string,
  src: string,
  defaultView?: string,
  knownPageIds?: ReadonlySet<string>,
  imported?: ImportedFactories,
): TsExtract {
  const SK = ts.SyntaxKind;
  const sf = ts.createSourceFile(
    relPath,
    src,
    ts.ScriptTarget.Latest,
    true,
    scriptKindFor(ts, relPath),
  );

  const locOf = (node: TsNode): {line: number; col: number} => {
    const lc = sf.getLineAndCharacterOfPosition(node.getStart(sf));
    return {line: lc.line + 1, col: lc.character + 1};
  };

  const unwrap = (node: TsNode | undefined): TsNode | undefined => {
    let cur = node;
    while (cur) {
      if (
        cur.kind === SK['AsExpression'] ||
        cur.kind === SK['TypeAssertionExpression'] ||
        cur.kind === SK['ParenthesizedExpression'] ||
        cur.kind === SK['NonNullExpression'] ||
        cur.kind === SK['SatisfiesExpression']
      ) {
        cur = cur.expression;
      } else {
        break;
      }
    }
    return cur;
  };

  const unwrapFreeze = (node: TsNode | undefined): TsNode | undefined => {
    const u = unwrap(node);
    if (!u) return undefined;
    if (u.kind === SK['CallExpression'] && u.arguments && u.arguments.length === 1) {
      const callee = unwrap(u.expression);
      if (callee?.kind === SK['Identifier'] && (callee.text === 'frz' || callee.text === 'freeze')) {
        return unwrapFreeze(u.arguments[0]);
      }
      if (
        callee?.kind === SK['PropertyAccessExpression'] &&
        callee.name?.text === 'freeze' &&
        callee.expression?.kind === SK['Identifier'] &&
        callee.expression.text === 'Object'
      ) {
        return unwrapFreeze(u.arguments[0]);
      }
    }
    return u;
  };

  const stringConsts = new Map<string, string>();
  const objectConsts = new Map<string, TsNode>();
  const tabRegistries = new Map<string, TabDef[]>();
  const imports: string[] = [];
  const importedNames: Array<{spec: string; names: Map<string, string>}> = [];

  const readString = (node: TsNode | undefined): string | undefined => {
    const u = unwrap(node);
    if (!u) return undefined;
    if (
      u.kind === SK['StringLiteral'] ||
      u.kind === SK['NoSubstitutionTemplateLiteral']
    ) {
      return u.text;
    }
    if (u.kind === SK['Identifier'] && u.text) {
      return stringConsts.get(u.text);
    }
    return undefined;
  };

  /** Reads every literal a (possibly nested conditional) expression can yield. */
  const readStrings = (node: TsNode | undefined): string[] => {
    const u = unwrap(node);
    if (!u) return [];
    if (u.kind === SK['ConditionalExpression']) {
      return [...new Set([...readStrings(u.whenTrue), ...readStrings(u.whenFalse)])];
    }
    if (
      u.kind === SK['BinaryExpression'] &&
      (u.operatorToken?.kind === SK['QuestionQuestionToken'] ||
        u.operatorToken?.kind === SK['BarBarToken'])
    ) {
      return [...new Set([...readStrings(u.left), ...readStrings(u.right)])];
    }
    const v = readString(u);
    return v ? [v] : [];
  };

  const setAction = (el: MutableElement, node: TsNode | undefined): void => {
    const vals = readStrings(node);
    if (vals.length === 0) return;
    if (!el.action) el.action = vals[0]!;
    for (const v of vals) el.actionVariants?.add(v);
  };

  const readPropName = (node: TsNode | undefined): string | undefined => {
    if (!node) return undefined;
    if (
      node.kind === SK['Identifier'] ||
      node.kind === SK['StringLiteral'] ||
      node.kind === SK['NoSubstitutionTemplateLiteral'] ||
      node.kind === SK['PrivateIdentifier']
    ) {
      return node.text;
    }
    return undefined;
  };

  const readObjString = (obj: TsNode | undefined, key: string): string | undefined => {
    const u = unwrapFreeze(obj);
    if (!u || u.kind !== SK['ObjectLiteralExpression'] || !u.properties) return undefined;
    for (const prop of u.properties) {
      if (prop.kind === SK['PropertyAssignment'] && readPropName(prop.name) === key) {
        return readString(prop.initializer);
      }
      if (prop.kind === SK['ShorthandPropertyAssignment'] && prop.name?.text === key) {
        return stringConsts.get(key);
      }
    }
    return undefined;
  };

  const readTabArray = (node: TsNode | undefined): TabDef[] => {
    const u = unwrapFreeze(node);
    if (!u || u.kind !== SK['ArrayLiteralExpression'] || !u.elements) return [];
    const out: TabDef[] = [];
    for (const elem of u.elements) {
      const obj = unwrapFreeze(elem);
      if (!obj) continue;
      if (obj.kind === SK['ObjectLiteralExpression']) {
        const id = readObjString(obj, 'id') ?? readObjString(obj, 'value') ?? readObjString(obj, 'key');
        const label = readObjString(obj, 'label') ?? readObjString(obj, 'title') ?? id;
        if (id && label) {
          out.push({id, label, line: locOf(obj).line});
        }
      } else if (
        obj.kind === SK['ArrayLiteralExpression'] &&
        obj.elements &&
        obj.elements.length >= 2
      ) {
        const id = readString(obj.elements[0]);
        const label = readString(obj.elements[1]);
        if (id && label) {
          out.push({id, label, line: locOf(obj).line});
        }
      }
    }
    return out;
  };

  const isCreateElementCall = (call: TsNode): TsNode | undefined => {
    if (call.kind !== SK['CallExpression'] || !call.arguments || call.arguments.length < 1) {
      return undefined;
    }
    const callee = unwrap(call.expression);
    if (
      callee?.kind === SK['PropertyAccessExpression'] &&
      callee.name?.text === 'createElement'
    ) {
      return call.arguments[0];
    }
    return undefined;
  };

  const isFunctionLike = (node: TsNode): boolean =>
    node.kind === SK['FunctionDeclaration'] ||
    node.kind === SK['FunctionExpression'] ||
    node.kind === SK['ArrowFunction'] ||
    node.kind === SK['MethodDeclaration'];

  interface FnCandidate {
    readonly name: string;
    readonly node: TsNode;
  }
  const fnCandidates: FnCandidate[] = [];
  const methodCandidates: FnCandidate[] = [];
  const routeViews: ViewEntry[] = [];

  // Pass 1: collect imports, constants, tab registries, *_PAGE_ID routes, and function candidates.
  const collectPass1 = (node: TsNode): void => {
    if (
      (node.kind === SK['ImportDeclaration'] || node.kind === SK['ExportDeclaration']) &&
      node.moduleSpecifier &&
      node.moduleSpecifier.kind === SK['StringLiteral'] &&
      node.moduleSpecifier.text
    ) {
      imports.push(node.moduleSpecifier.text);
      const names = new Map<string, string>();
      const collectNames = (n: TsNode): void => {
        if (n.kind === SK['ImportSpecifier'] && n.name?.text) names.set(n.propertyName?.text ?? n.name.text, n.name.text);
        ts.forEachChild(n, collectNames);
      };
      collectNames(node);
      if (names.size > 0) importedNames.push({spec: node.moduleSpecifier.text, names});
    }
    if (node.kind === SK['VariableDeclaration'] && node.name?.kind === SK['Identifier'] && node.name.text) {
      const name = node.name.text;
      const init = unwrap(node.initializer);
      if (init) {
        if (init.kind === SK['StringLiteral'] || init.kind === SK['NoSubstitutionTemplateLiteral']) {
          if (init.text !== undefined) {
            stringConsts.set(name, init.text);
            if (
              /^[A-Z0-9_]+_PAGE_ID$/.test(name) &&
              init.text.length > 0 &&
              (!knownPageIds || !knownPageIds.has(init.text))
            ) {
              const loc = locOf(node);
              routeViews.push({
                id: `view:route:${pkg}:${init.text}`,
                kind: 'view',
                subtype: 'route',
                package: pkg,
                file: relPath,
                line: loc.line,
                name: init.text,
                label: init.text,
                route: `?view=${init.text}`,
                view: init.text,
              });
            }
          }
        } else if (init.kind === SK['ObjectLiteralExpression']) {
          objectConsts.set(name, init);
        } else if (init.kind === SK['ArrowFunction'] || init.kind === SK['FunctionExpression']) {
          fnCandidates.push({name, node: init});
        }
        if (/(^|_)TABS$/i.test(name) || /Tabs$/.test(name)) {
          const defs = readTabArray(init);
          if (defs.length > 0) tabRegistries.set(name, defs);
        }
      }
    } else if (node.kind === SK['FunctionDeclaration'] && node.name?.text) {
      fnCandidates.push({name: node.name.text, node});
    } else if (node.kind === SK['MethodDeclaration'] && readPropName(node.name)) {
      methodCandidates.push({name: readPropName(node.name)!, node});
    }
    ts.forEachChild(node, collectPass1);
  };
  collectPass1(sf);

  // Detect local DOM factory/wrapper helpers with a short fixed-point pass so
  // chained wrappers (e.g. mkEl -> mkTaskEl -> doc.createElement) resolve.
  const wrappers = new Map<string, WrapperSpec>();
  const localFnNames = new Set(fnCandidates.map((f) => f.name));
  for (const [name, w] of imported?.wrappers ?? []) {
    if (!localFnNames.has(name)) wrappers.set(name, {...w, callCount: 0});
  }
  const paramIndexByHint = (params: readonly string[], names: readonly string[]): number | undefined => {
    for (const n of names) {
      const idx = params.findIndex((p) => p.toLowerCase() === n);
      if (idx >= 0) return idx;
    }
    return undefined;
  };

  for (let iter = 0; iter < 3; iter += 1) {
    let changed = false;
    for (const cand of fnCandidates) {
      if (wrappers.has(cand.name)) continue;
      const fn = cand.node;
      const rawParams = fn.parameters ?? [];
      if (rawParams.length === 0 || rawParams.length > 8) continue;
      const paramNames = rawParams.map((p) =>
        p.name?.kind === SK['Identifier'] && p.name.text ? p.name.text : '',
      );
      const body = fn.body;
      if (!body) continue;
      // Only consider concise factory helpers (not full render/mount functions).
      const bodyLines =
        sf.getLineAndCharacterOfPosition(body.end).line -
        sf.getLineAndCharacterOfPosition(body.pos).line +
        1;
      if (bodyLines > 35) continue;

      let primaryCall: TsNode | undefined;
      let returnedVar: string | undefined;
      const createdVars = new Map<string, {fixedTag?: string; tagParam?: number}>();

      const inspectCall = (call: TsNode): {fixedTag?: string; tagParam?: number} | undefined => {
        const ceArg = isCreateElementCall(call);
        if (ceArg) {
          const u = unwrap(ceArg);
          if (u?.kind === SK['Identifier'] && u.text) {
            const pIdx = paramNames.indexOf(u.text);
            if (pIdx >= 0) return {tagParam: pIdx};
          }
          const lit = readString(ceArg);
          if (lit) return {fixedTag: lit.toLowerCase()};
          return undefined;
        }
        if (call.kind === SK['CallExpression'] && call.arguments) {
          const callee = unwrap(call.expression);
          if (callee?.kind === SK['Identifier'] && callee.text) {
            const target = wrappers.get(callee.text);
            if (target) {
              if (target.fixedTag) return {fixedTag: target.fixedTag};
              if (target.tagParam !== undefined && call.arguments[target.tagParam]) {
                const arg = unwrap(call.arguments[target.tagParam]);
                if (arg?.kind === SK['Identifier'] && arg.text) {
                  const pIdx = paramNames.indexOf(arg.text);
                  if (pIdx >= 0) return {tagParam: pIdx};
                }
                const lit = readString(arg);
                if (lit) return {fixedTag: lit.toLowerCase()};
              }
            }
          }
        }
        return undefined;
      };

      let resolved: {fixedTag?: string; tagParam?: number} | undefined;
      if (body.kind !== SK['Block']) {
        const u = unwrap(body);
        if (u?.kind === SK['CallExpression']) {
          primaryCall = u;
          resolved = inspectCall(u);
        }
      } else if (body.statements) {
        let createCount = 0;
        for (const stmt of body.statements) {
          if (stmt.kind === SK['VariableStatement'] && stmt.declarationList) {
            for (const decl of stmt.declarationList.declarations) {
              if (decl.name?.kind === SK['Identifier'] && decl.name.text) {
                const init = unwrap(decl.initializer);
                if (init?.kind === SK['CallExpression']) {
                  const info = inspectCall(init);
                  if (info) {
                    createdVars.set(decl.name.text, info);
                    createCount += 1;
                  }
                }
              }
            }
          } else if (stmt.kind === SK['ReturnStatement'] && stmt.expression) {
            const ret = unwrap(stmt.expression);
            if (ret?.kind === SK['Identifier'] && ret.text) {
              returnedVar = ret.text;
            } else if (ret?.kind === SK['CallExpression']) {
              primaryCall = ret;
            }
          }
        }
        if (returnedVar && createdVars.has(returnedVar) && createCount <= 2) {
          resolved = createdVars.get(returnedVar);
        } else if (primaryCall && createCount === 0) {
          resolved = inspectCall(primaryCall);
        }
      }

      if (!resolved) continue;
      if (
        resolved.fixedTag &&
        !INTERACTIVE_TAGS.has(resolved.fixedTag) &&
        !MODAL_TAGS.has(resolved.fixedTag)
      ) {
        continue;
      }
      // Avoid treating a 1-arg component builder like buildPanel(doc) as a button factory
      // unless it actually accepts a distinguishing tag/label/action/part/title/opts arg.
      const labelParam = paramIndexByHint(paramNames, ['label', 'text', 'lbl', 'txt', 'caption']);
      const actionParam = paramIndexByHint(paramNames, ['action', 'act', 'actionid', 'cmd', 'mode']);
      const partParam = paramIndexByHint(paramNames, ['part', 'datapart', 'partname']);
      const classParam = paramIndexByHint(paramNames, ['cls', 'classname', 'class', 'klass']);
      const titleParam = paramIndexByHint(paramNames, ['title', 'arialabel', 'heading', 'tooltip']);
      const testidParam = paramIndexByHint(paramNames, ['testid']);
      const optsParam = paramIndexByHint(paramNames, ['opts', 'options', 'attrs', 'props']);
      if (
        resolved.fixedTag &&
        labelParam === undefined &&
        actionParam === undefined &&
        partParam === undefined &&
        titleParam === undefined &&
        testidParam === undefined &&
        optsParam === undefined
      ) {
        continue;
      }
      wrappers.set(cand.name, {
        name: cand.name,
        node: fn,
        ...(resolved.fixedTag ? {fixedTag: resolved.fixedTag} : {}),
        ...(resolved.tagParam !== undefined ? {tagParam: resolved.tagParam} : {}),
        ...(labelParam !== undefined ? {labelParam} : {}),
        ...(actionParam !== undefined ? {actionParam} : {}),
        ...(partParam !== undefined ? {partParam} : {}),
        ...(classParam !== undefined ? {classParam} : {}),
        ...(titleParam !== undefined ? {titleParam} : {}),
        ...(testidParam !== undefined ? {testidParam} : {}),
        ...(optsParam !== undefined ? {optsParam} : {}),
        callCount: 0,
      });
      changed = true;
    }
    if (!changed) break;
  }

  // Detect helpers whose positional parameter becomes `data-action` (directly or
  // by forwarding it to another such helper), e.g. addBtn(label, kind, action).
  const sinks = new Map<string, ActionSinkSpec>();
  for (const [name, k] of imported?.sinks ?? []) {
    if (!localFnNames.has(name)) sinks.set(name, k);
  }
  const calleeName = (call: TsNode): string | undefined => {
    const c = unwrap(call.expression);
    if (c?.kind === SK['Identifier']) return c.text;
    if (c?.kind === SK['PropertyAccessExpression'] && c.expression?.kind === SK['ThisKeyword']) {
      return c.name?.text;
    }
    return undefined;
  };
  const isActionTarget = (lhs: TsNode | undefined): boolean => {
    const l = unwrap(lhs);
    if (l?.kind === SK['PropertyAccessExpression']) {
      const o = unwrap(l.expression);
      return l.name?.text === 'action' && o?.name?.text === 'dataset';
    }
    if (l?.kind === SK['ElementAccessExpression']) {
      const o = unwrap(l.expression);
      return readString(l.argumentExpression) === 'action' && o?.name?.text === 'dataset';
    }
    return false;
  };
  for (let iter = 0; iter < 3; iter += 1) {
    let changed = false;
    for (const cand of [...fnCandidates, ...methodCandidates]) {
      if (sinks.has(cand.name) || !cand.node.body) continue;
      const params = (cand.node.parameters ?? []).map((p) =>
        p.name?.kind === SK['Identifier'] && p.name.text ? p.name.text : '',
      );
      if (params.length === 0) continue;
      let hit = -1;
      const scan = (n: TsNode): void => {
        if (hit >= 0) return;
        let val: TsNode | undefined;
        if (
          n.kind === SK['BinaryExpression'] &&
          n.operatorToken?.kind === SK['EqualsToken'] &&
          isActionTarget(n.left)
        ) {
          val = unwrap(n.right);
        } else if (n.kind === SK['CallExpression'] && n.arguments) {
          const c = unwrap(n.expression);
          if (c?.name?.text === 'setAttribute' && readString(n.arguments[0]) === 'data-action') {
            val = unwrap(n.arguments[1]);
          } else {
            const k = sinks.get(calleeName(n) ?? '');
            if (k) val = unwrap(n.arguments[k.actionParam]);
          }
        }
        if (val?.kind === SK['Identifier'] && val.text) hit = params.indexOf(val.text);
        ts.forEachChild(n, scan);
      };
      scan(cand.node.body);
      if (hit < 0) continue;
      const labelParam = paramIndexByHint(params, ['label', 'text', 'lbl', 'txt', 'caption', 'title', 'arialabel']);
      sinks.set(cand.name, {
        name: cand.name,
        actionParam: hit,
        ...(labelParam !== undefined ? {labelParam} : {}),
      });
      changed = true;
    }
    if (!changed) break;
  }

  const wrapperByNode = new Map<TsNode, WrapperSpec>();
  for (const w of wrappers.values()) {
    if (w.fixedTag && w.node) wrapperByNode.set(w.node, w);
  }

  const elements: MutableElement[] = [];
  const elementByCall = new Map<TsNode, MutableElement>();
  const extraModals: ModalEntry[] = [];
  const extraActions: ActionEntry[] = [];
  const extraViews: ViewEntry[] = [...routeViews];
  const emittedTabRegistryKeys = new Set<string>();

  // Emit declared tab registries (e.g. SUITE_DRAWER_TABS, EXPLORE_LENS_TABS).
  for (const [regName, defs] of [...tabRegistries.entries()].sort((a, b) => cmpStr(a[0], b[0]))) {
    for (const def of defs) {
      const key = `${def.line}:${def.id}`;
      if (emittedTabRegistryKeys.has(key)) continue;
      emittedTabRegistryKeys.add(key);
      extraViews.push({
        id: `view:tab:${relPath}:${def.line}:${slugify(def.id)}`,
        kind: 'view',
        subtype: 'tab',
        package: pkg,
        file: relPath,
        line: def.line,
        name: def.id,
        label: def.label,
        scope: regName,
        ...(defaultView ? {view: defaultView} : {}),
      });
    }
  }

  const targetKeyOf = (node: TsNode | undefined): string | undefined => {
    const u = unwrap(node);
    if (!u) return undefined;
    if (u.kind === SK['Identifier'] && u.text) return u.text;
    if (
      u.kind === SK['PropertyAccessExpression'] &&
      u.expression?.kind === SK['ThisKeyword'] &&
      u.name?.text
    ) {
      return `this.${u.name.text}`;
    }
    return undefined;
  };

  const extractHandlerSignals = (
    handler: TsNode | undefined,
    eventName: string,
  ): {keys: string[]; delegatedActions: string[]} => {
    const keys = new Set<string>();
    const delegatedActions = new Set<string>();
    if (!handler) return {keys: [], delegatedActions: []};
    const isKeyEv = eventName === 'keydown';
    const scan = (n: TsNode): void => {
      if (n.kind === SK['BinaryExpression'] && n.left && n.right && n.operatorToken) {
        const op = n.operatorToken.kind;
        if (op === SK['EqualsEqualsEqualsToken'] || op === SK['EqualsEqualsToken']) {
          const checkPair = (lhs: TsNode, rhs: TsNode): void => {
            const val = readString(rhs);
            if (!val) return;
            const lu = unwrap(lhs);
            if (
              isKeyEv &&
              lu?.kind === SK['PropertyAccessExpression'] &&
              lu.name?.text === 'key' &&
              val.length <= 24
            ) {
              keys.add(val);
            } else if (
              lu?.kind === SK['Identifier'] &&
              (lu.text === 'action' || lu.text === 'act') &&
              val.length <= 64
            ) {
              delegatedActions.add(val);
            } else if (
              lu?.kind === SK['ElementAccessExpression'] &&
              readString(lu.argumentExpression) === 'action'
            ) {
              delegatedActions.add(val);
            } else if (
              lu?.kind === SK['PropertyAccessExpression'] &&
              lu.name?.text === 'action'
            ) {
              delegatedActions.add(val);
            }
          };
          checkPair(n.left, n.right);
          checkPair(n.right, n.left);
        }
      } else if (n.kind === SK['SwitchStatement'] && n.expression && n.caseBlock) {
        const eu = unwrap(n.expression);
        const isKeySwitch =
          isKeyEv && eu?.kind === SK['PropertyAccessExpression'] && eu.name?.text === 'key';
        const isActSwitch =
          eu?.kind === SK['Identifier'] && (eu.text === 'action' || eu.text === 'act');
        if (isKeySwitch || isActSwitch) {
          for (const cl of n.caseBlock.clauses) {
            if (cl.kind === SK['CaseClause'] && cl.expression) {
              const v = readString(cl.expression);
              if (v && v.length <= 64) {
                if (isKeySwitch) keys.add(v);
                else delegatedActions.add(v);
              }
            }
          }
        }
      }
      ts.forEachChild(n, scan);
    };
    scan(handler);
    return {
      keys: [...keys].sort(cmpStr),
      delegatedActions: [...delegatedActions].sort(cmpStr),
    };
  };

  const consumedDescriptors = new Set<TsNode>();

  const applyDatasetObject = (el: MutableElement, node: TsNode | undefined): void => {
    const u = unwrap(node);
    for (const prop of u?.properties ?? []) {
      if (prop.kind !== SK['PropertyAssignment']) continue;
      const k = readPropName(prop.name);
      if (k === 'action') setAction(el, prop.initializer);
      else if (k) applyDatasetKey(el, k, readString(prop.initializer));
    }
  };

  const applyOptsObject = (el: MutableElement, node: TsNode | undefined): void => {
    const u = unwrap(node);
    if (!u || u.kind !== SK['ObjectLiteralExpression'] || !u.properties) return;
    consumedDescriptors.add(u);
    for (const prop of u.properties) {
      if (prop.kind !== SK['PropertyAssignment']) continue;
      const k = readPropName(prop.name);
      if (!k) continue;
      const v = readString(prop.initializer);
      if (k === 'text' || k === 'textContent' || k === 'label' || k === 'heading') {
        if (v && !el.label) el.label = v;
      } else if (k === 'action') {
        setAction(el, prop.initializer);
      } else if (k === 'dataset') {
        applyDatasetObject(el, prop.initializer);
      } else if (k === 'part') {
        if (v) el.part = v;
      } else if (k === 'testid') {
        if (v) el.testid = v;
      } else if (k === 'ariaLabel') {
        if (v) el.ariaLabel = v;
      } else if (k === 'cls' || k === 'className' || k === 'class') {
        addClasses(el, v);
      } else if (k.startsWith('on') && k.length > 2) {
        const ev = k.slice(2).toLowerCase();
        if (ACTION_EVENTS.has(ev)) el.events.add(ev);
      } else {
        applyAttr(el, k, v, true);
      }
    }
  };

  const scopeStack: string[] = [];
  const bindingStack: Array<Map<string, MutableElement>> = [new Map()];
  const paramStack: Array<Set<string>> = [new Set()];
  const activeWrapperStack: WrapperSpec[] = [];

  const currentScope = (): string =>
    scopeStack.length > 0 ? scopeStack.join('.') : '<module>';

  const lookupBinding = (key: string | undefined): MutableElement | undefined => {
    if (!key) return undefined;
    for (let i = bindingStack.length - 1; i >= 0; i -= 1) {
      const hit = bindingStack[i]!.get(key);
      if (hit) return hit;
    }
    return undefined;
  };

  const isParamName = (name: string): boolean => {
    for (let i = paramStack.length - 1; i >= 0; i -= 1) {
      if (paramStack[i]!.has(name)) return true;
    }
    return false;
  };

  const createTrackedElement = (
    tag: string,
    node: TsNode,
    varName?: string,
  ): MutableElement => {
    const loc = locOf(node);
    const el: MutableElement = {
      tag: tag.toLowerCase(),
      line: loc.line,
      col: loc.col,
      scope: currentScope(),
      ...(activeWrapperStack.length > 0
        ? {insideFixedWrapper: activeWrapperStack[activeWrapperStack.length - 1]}
        : {}),
      hasHref: false,
      classes: new Set(),
      events: new Set(),
      keys: new Set(),
      delegatedActions: new Set(),
      actionVariants: new Set(),
      tabs: [],
      ...(varName ? {varName} : {}),
    };
    const owner = el.insideFixedWrapper;
    if (owner && !owner.template && owner.fixedTag === el.tag) owner.template = el;
    elements.push(el);
    return el;
  };

  const tryCreateFromExpr = (
    expr: TsNode | undefined,
    varName?: string,
  ): MutableElement | undefined => {
    const u = unwrap(expr);
    if (!u) return undefined;
    const existing = elementByCall.get(u);
    if (existing) {
      if (varName && !existing.varName) existing.varName = varName;
      return existing;
    }
    if (
      u.kind === SK['BinaryExpression'] &&
      u.right &&
      (u.operatorToken?.kind === SK['QuestionQuestionToken'] ||
        u.operatorToken?.kind === SK['BarBarToken'])
    ) {
      return tryCreateFromExpr(u.right, varName);
    }
    if (u.kind === SK['ConditionalExpression']) {
      return tryCreateFromExpr(u.whenTrue, varName) ?? tryCreateFromExpr(u.whenFalse, varName);
    }
    if (u.kind === SK['BinaryExpression'] && u.operatorToken?.kind === SK['EqualsToken']) {
      const key = targetKeyOf(u.left);
      const inner = tryCreateFromExpr(u.right, varName ?? key);
      if (inner && key) bindingStack[bindingStack.length - 1]!.set(key, inner);
      return inner;
    }
    if (u.kind === SK['NewExpression'] && u.expression?.kind === SK['Identifier']) {
      const mapped = CTOR_TO_TAG.get(u.expression.text ?? '');
      if (mapped) {
        const el = createTrackedElement(mapped, u, varName);
        elementByCall.set(u, el);
        return el;
      }
    }
    if (u.kind !== SK['CallExpression'] || !u.arguments) return undefined;

    const ceArg = isCreateElementCall(u);
    if (ceArg) {
      const tag = readString(ceArg) ?? readStrings(ceArg).find((t) => INTERACTIVE_TAGS.has(t));
      if (!tag) return undefined;
      const el = createTrackedElement(tag, u, varName);
      elementByCall.set(u, el);
      return el;
    }

    const callee = unwrap(u.expression);
    // Object.assign(doc.createElement('imp-button'), {variant, className, ...})
    if (
      callee?.kind === SK['PropertyAccessExpression'] &&
      callee.name?.text === 'assign' &&
      callee.expression?.text === 'Object' &&
      u.arguments.length >= 2
    ) {
      const target = unwrap(u.arguments[0]);
      const el = tryCreateFromExpr(target, varName);
      if (el) {
        for (const arg of u.arguments.slice(1)) applyOptsObject(el, arg);
        elementByCall.set(u, el);
      }
      return el;
    }
    // Support host.reuseShell(key, tag, initFn) pattern.
    if (
      callee?.kind === SK['PropertyAccessExpression'] &&
      callee.name?.text === 'reuseShell' &&
      u.arguments.length >= 2
    ) {
      const tag = readString(u.arguments[1]);
      if (tag) {
        const el = createTrackedElement(tag, u, varName);
        const keyStr = readString(u.arguments[0]);
        if (keyStr && !el.label) el.label = keyStr;
        elementByCall.set(u, el);
        return el;
      }
    }

    if (callee?.kind === SK['Identifier'] && callee.text) {
      const w = wrappers.get(callee.text);
      if (w) {
        const tag =
          w.fixedTag ??
          (w.tagParam !== undefined ? readString(u.arguments[w.tagParam]) : undefined);
        if (!tag) return undefined;
        w.callCount += 1;
        const el = createTrackedElement(tag, u, varName);
        if (w.fixedTag) el.factory = w;
        if (w.labelParam !== undefined) {
          const v = readString(u.arguments[w.labelParam]);
          if (v) el.label = v;
        }
        if (w.actionParam !== undefined) {
          setAction(el, u.arguments[w.actionParam]);
        }
        if (w.partParam !== undefined) {
          const v = readString(u.arguments[w.partParam]);
          if (v) el.part = v;
        }
        if (w.classParam !== undefined) {
          addClasses(el, readString(u.arguments[w.classParam]));
        }
        if (w.titleParam !== undefined) {
          const v = readString(u.arguments[w.titleParam]);
          if (v) el.title = v;
        }
        if (w.testidParam !== undefined) {
          const v = readString(u.arguments[w.testidParam]);
          if (v) el.testid = v;
        }
        if (w.optsParam !== undefined) {
          applyOptsObject(el, u.arguments[w.optsParam]);
        }
        elementByCall.set(u, el);
        return el;
      }
      // Imported/external generic DOM helpers (e.g. h('button', { ... }, 'Save')
      // or mkEl(doc, 'button', 'cls', 'Save')).
      if (GENERIC_HELPER_NAMES.has(callee.text) && u.arguments.length >= 1) {
        const a0 = unwrap(u.arguments[0]);
        const hasDocArg =
          a0?.kind === SK['Identifier'] &&
          (a0.text === 'doc' || a0.text === 'document' || a0.text === 'd');
        const tagIdx = hasDocArg ? 1 : 0;
        const tag = readString(u.arguments[tagIdx]);
        if (tag && /^[a-z][a-z0-9-]*$/.test(tag)) {
          const el = createTrackedElement(tag, u, varName);
          const a1 = unwrap(u.arguments[tagIdx + 1]);
          if (a1?.kind === SK['ObjectLiteralExpression']) {
            applyOptsObject(el, a1);
          } else {
            addClasses(el, readString(a1));
          }
          const a2 = readString(u.arguments[tagIdx + 2]);
          if (a2 && !el.label) el.label = a2;
          const a3 = readString(u.arguments[tagIdx + 3]);
          if (a3 && !el.part && callee.text !== 'h') el.part = a3;
          elementByCall.set(u, el);
          return el;
        }
      }
    }
    return undefined;
  };

  /**
   * Applies a `data-action` literal. When the element was created elsewhere
   * (function parameter, field of another module), emits a standalone control
   * so the action is never silently dropped.
   */
  const assignAction = (
    el: MutableElement | undefined,
    owner: TsNode | undefined,
    value: TsNode,
    at: TsNode,
  ): void => {
    if (el) {
      setAction(el, value);
      return;
    }
    if (readStrings(value).length === 0) return;
    const key = targetKeyOf(owner);
    const made = createTrackedElement('', at, key);
    setAction(made, value);
    if (key) bindingStack[bindingStack.length - 1]!.set(key, made);
  };

  const DESCRIPTOR_KEYS = new Set([
    'label', 'ariaLabel', 'icon', 'iconOnly', 'variant', 'text', 'onClick', 'onPress', 'cls', 'className', 'part',
  ]);

  /** `{action: 'run-now', label: 'Run now', icon: 'play'}` button descriptors. */
  const tryDescriptor = (node: TsNode): void => {
    if (consumedDescriptors.has(node) || !node.properties) return;
    let action: TsNode | undefined;
    let uiKeys = 0;
    for (const prop of node.properties) {
      const k = readPropName(prop.name);
      if (!k) continue;
      if (k === 'action' && prop.kind === SK['PropertyAssignment']) action = prop.initializer;
      else if (DESCRIPTOR_KEYS.has(k)) uiKeys += 1;
    }
    if (!action || uiKeys === 0 || readStrings(action).length === 0) return;
    applyOptsObject(createTrackedElement('', node), node);
  };

  const trySinkCall = (node: TsNode): void => {
    const k = sinks.get(calleeName(node) ?? '');
    if (!k || elementByCall.has(node)) return;
    const arg = node.arguments?.[k.actionParam];
    if (!arg || readStrings(arg).length === 0) return;
    const el = createTrackedElement('', node);
    setAction(el, arg);
    if (k.labelParam !== undefined) {
      const label = readStrings(node.arguments?.[k.labelParam])[0];
      if (label) el.label = label;
    }
    elementByCall.set(node, el);
  };

  const readTemplateText = (node: TsNode): string | undefined => {
    const u = unwrap(node);
    if (!u) return undefined;
    if (u.kind === SK['StringLiteral'] || u.kind === SK['NoSubstitutionTemplateLiteral']) {
      return u.text;
    }
    if (u.kind === SK['TemplateExpression'] && u.head && u.templateSpans) {
      let out = u.head.text ?? '';
      for (const span of u.templateSpans) {
        out += '\0';
        out += span.literal?.text ?? '';
      }
      return out;
    }
    return undefined;
  };

  const recordTabsAssignment = (el: MutableElement | undefined, rhs: TsNode): void => {
    const u = unwrap(rhs);
    if (!u) return;
    if (u.kind === SK['Identifier'] && u.text && tabRegistries.has(u.text)) {
      const defs = tabRegistries.get(u.text)!;
      if (el) {
        for (const d of defs) if (!el.tabs.includes(d.id)) el.tabs.push(d.id);
      }
      return;
    }
    const defs = readTabArray(u);
    for (const d of defs) {
      if (el && !el.tabs.includes(d.id)) el.tabs.push(d.id);
      const key = `${d.line}:${d.id}`;
      if (!emittedTabRegistryKeys.has(key)) {
        emittedTabRegistryKeys.add(key);
        extraViews.push({
          id: `view:tab:${relPath}:${d.line}:${slugify(d.id)}`,
          kind: 'view',
          subtype: 'tab',
          package: pkg,
          file: relPath,
          line: d.line,
          name: d.id,
          label: d.label,
          scope: currentScope(),
          ...(defaultView ? {view: defaultView} : {}),
        });
      }
    }
  };

  const nameOfFn = (node: TsNode): string | undefined => {
    if (node.name) return readPropName(node.name);
    const p = node.parent;
    if (p?.kind === SK['VariableDeclaration'] && p.name?.kind === SK['Identifier']) {
      return p.name.text;
    }
    if (p?.kind === SK['PropertyAssignment'] && p.name) {
      return readPropName(p.name);
    }
    return undefined;
  };

  // Pass 2: walk AST with lexical scope, binding, and wrapper tracking.
  const visit = (node: TsNode): void => {
    let pushedScope = false;
    let pushedBindings = false;
    let pushedParams = false;
    let pushedWrapper = false;

    if (node.kind === SK['ClassDeclaration'] || node.kind === SK['ClassExpression']) {
      const cn = node.name?.text;
      if (cn) {
        scopeStack.push(cn);
        pushedScope = true;
      }
      bindingStack.push(new Map());
      pushedBindings = true;
    } else if (isFunctionLike(node)) {
      const fnName = nameOfFn(node);
      if (fnName) {
        scopeStack.push(fnName);
        pushedScope = true;
      }
      bindingStack.push(new Map());
      pushedBindings = true;
      const ps = new Set<string>();
      for (const p of node.parameters ?? []) {
        if (p.name?.kind === SK['Identifier'] && p.name.text) ps.add(p.name.text);
      }
      paramStack.push(ps);
      pushedParams = true;
      const w = wrapperByNode.get(node);
      if (w) {
        activeWrapperStack.push(w);
        pushedWrapper = true;
      }
    } else if (node.kind === SK['Block'] && node.parent && !isFunctionLike(node.parent)) {
      bindingStack.push(new Map());
      pushedBindings = true;
    }

    if (
      node.kind === SK['VariableDeclaration'] &&
      node.name?.kind === SK['Identifier'] &&
      node.name.text &&
      node.initializer
    ) {
      const el = tryCreateFromExpr(node.initializer, node.name.text);
      if (el) {
        bindingStack[bindingStack.length - 1]!.set(node.name.text, el);
      }
    } else if (
      node.kind === SK['BinaryExpression'] &&
      node.operatorToken?.kind === SK['EqualsToken'] &&
      node.left &&
      node.right
    ) {
      const lhs = unwrap(node.left);
      const rhs = node.right;
      // this._x = doc.createElement(...) or x = doc.createElement(...)
      const lhsKey = targetKeyOf(lhs);
      if (lhsKey) {
        const created = tryCreateFromExpr(rhs, lhsKey);
        if (created) {
          bindingStack[bindingStack.length - 1]!.set(lhsKey, created);
        }
      }
      if (lhs?.kind === SK['PropertyAccessExpression'] && lhs.name?.text) {
        const prop = lhs.name.text;
        const owner = unwrap(lhs.expression);
        if (
          owner?.kind === SK['PropertyAccessExpression'] &&
          owner.name?.text === 'dataset'
        ) {
          const el = lookupBinding(targetKeyOf(owner.expression));
          if (prop === 'action') assignAction(el, owner.expression, rhs, node);
          else if (el) applyDatasetKey(el, prop, readString(rhs));
        } else {
          const ownerKey = targetKeyOf(owner);
          const el = lookupBinding(ownerKey);
          if (prop === 'innerHTML') {
            const html = readTemplateText(rhs);
            if (html) extractHtmlTags(html, locOf(rhs).line, currentScope(), elements);
          } else if (prop === 'tabs') {
            recordTabsAssignment(el, rhs);
          } else if (prop.startsWith('on') && ACTION_EVENTS.has(prop.slice(2))) {
            const ev = prop.slice(2);
            const sigs = extractHandlerSignals(rhs, ev);
            if (el) {
              el.events.add(ev);
              for (const k of sigs.keys) el.keys.add(k);
              for (const a of sigs.delegatedActions) el.delegatedActions.add(a);
            } else {
              const loc = locOf(node);
              const tgt = ownerKey ?? '<element>';
              extraActions.push({
                id: `action:event:${relPath}:${loc.line}:${ev}:${slugify(tgt)}`,
                kind: 'action',
                subtype: 'event_binding',
                package: pkg,
                file: relPath,
                line: loc.line,
                label: `${tgt}.${prop}`,
                scope: currentScope(),
                ...(defaultView ? {view: defaultView} : {}),
                events: [ev],
                ...(sigs.keys.length > 0 ? {keys: sigs.keys} : {}),
                ...(sigs.delegatedActions.length > 0
                  ? {delegated_actions: sigs.delegatedActions}
                  : {}),
                target: tgt,
              });
            }
          } else if (el) {
            const val = readString(rhs);
            if (prop === 'textContent' || prop === 'innerText') {
              if (val && !el.label) el.label = val;
            } else if (prop === 'ariaLabel') {
              if (val) el.ariaLabel = val;
            } else if (prop === 'interactive' && rhs.kind === SK['TrueKeyword']) {
              // `<imp-row interactive>` renders as a button.
              el.role ??= 'button';
            } else if (prop === 'href') {
              el.hasHref = true;
              if (val) el.href = val;
            } else if (prop === 'className') {
              addClasses(el, val);
            } else {
              applyAttr(el, prop, val, true);
            }
          }
        }
      } else if (lhs?.kind === SK['ElementAccessExpression']) {
        const owner = unwrap(lhs.expression);
        if (
          owner?.kind === SK['PropertyAccessExpression'] &&
          owner.name?.text === 'dataset'
        ) {
          const el = lookupBinding(targetKeyOf(owner.expression));
          const dk = readString(lhs.argumentExpression);
          if (dk === 'action') assignAction(el, owner.expression, rhs, node);
          else if (el && dk) applyDatasetKey(el, dk, readString(rhs));
        }
      }
    } else if (node.kind === SK['CallExpression'] && node.arguments) {
      // Ensure inline (unassigned) element creations are captured.
      tryCreateFromExpr(node);
      trySinkCall(node);
      const callee = unwrap(node.expression);

      // confirmGate({ title, confirmLabel, ... })
      if (
        (callee?.kind === SK['Identifier'] && callee.text === 'confirmGate') ||
        (callee?.kind === SK['PropertyAccessExpression'] && callee.name?.text === 'confirmGate')
      ) {
        const loc = locOf(node);
        const opts = node.arguments[0];
        const title =
          readObjString(opts, 'title') ||
          readObjString(opts, 'confirmLabel') ||
          readObjString(opts, 'description') ||
          currentScope();
        extraModals.push({
          id: `modal:confirm_gate:${relPath}:${loc.line}:${slugify(title, 'confirm-gate')}`,
          kind: 'modal',
          subtype: 'confirm_gate',
          package: pkg,
          file: relPath,
          line: loc.line,
          label: title,
          tag: 'imp-confirm-gate',
          scope: currentScope(),
          ...(defaultView ? {view: defaultView} : {}),
        });
      }

      if (callee?.kind === SK['Identifier'] && callee.text === 'bindButtonRole' && node.arguments[0]) {
        const pressed = lookupBinding(targetKeyOf(node.arguments[0]));
        if (pressed) pressed.role ??= 'button';
      }

      if (callee?.kind === SK['PropertyAccessExpression'] && callee.name?.text) {
        const m = callee.name.text;
        const recv = unwrap(callee.expression);
        const recvKey = targetKeyOf(recv);
        const el = lookupBinding(recvKey);

        if (m === 'assign' && recv?.text === 'Object') {
          const tgt = unwrap(node.arguments[0]);
          if (tgt?.kind === SK['PropertyAccessExpression'] && tgt.name?.text === 'dataset') {
            const dsEl = lookupBinding(targetKeyOf(tgt.expression));
            if (dsEl) for (const arg of node.arguments.slice(1)) applyDatasetObject(dsEl, arg);
          } else {
            const known = lookupBinding(targetKeyOf(tgt));
            if (known) for (const arg of node.arguments.slice(1)) applyOptsObject(known, arg);
          }
        } else if (
          m === 'setAttribute' &&
          node.arguments.length >= 2 &&
          readString(node.arguments[0]) === 'data-action'
        ) {
          assignAction(el, callee.expression, node.arguments[1]!, node);
        } else if (m === 'setAttribute' && node.arguments.length >= 2 && el) {
          const attr = readString(node.arguments[0]);
          if (attr) applyAttr(el, attr, readString(node.arguments[1]), true);
        } else if (
          m === 'add' &&
          recv?.kind === SK['PropertyAccessExpression'] &&
          recv.name?.text === 'classList'
        ) {
          const clsEl = lookupBinding(targetKeyOf(recv.expression));
          if (clsEl) {
            for (const arg of node.arguments) addClasses(clsEl, readString(arg));
          }
        } else if (m === 'insertAdjacentHTML' && node.arguments.length >= 2) {
          const html = readTemplateText(node.arguments[1]!);
          if (html) extractHtmlTags(html, locOf(node.arguments[1]!).line, currentScope(), elements);
        } else if (m === 'addEventListener' && node.arguments.length >= 2) {
          const ev = readString(node.arguments[0]);
          if (ev && ACTION_EVENTS.has(ev)) {
            const sigs = extractHandlerSignals(node.arguments[1], ev);
            if (el) {
              el.events.add(ev);
              for (const k of sigs.keys) el.keys.add(k);
              for (const a of sigs.delegatedActions) el.delegatedActions.add(a);
            } else {
              const loc = locOf(node);
              const tgt = recvKey ?? '<element>';
              extraActions.push({
                id: `action:event:${relPath}:${loc.line}:${ev}:${slugify(tgt)}`,
                kind: 'action',
                subtype: 'event_binding',
                package: pkg,
                file: relPath,
                line: loc.line,
                label: `${tgt} on ${ev}`,
                scope: currentScope(),
                ...(defaultView ? {view: defaultView} : {}),
                events: [ev],
                ...(sigs.keys.length > 0 ? {keys: sigs.keys} : {}),
                ...(sigs.delegatedActions.length > 0
                  ? {delegated_actions: sigs.delegatedActions}
                  : {}),
                target: tgt,
              });
            }
          }
        } else if (
          (m === 'registerCommand' || (m === 'register' && recvKey === 'commands')) &&
          node.arguments.length >= 1
        ) {
          const arg0 = unwrap(node.arguments[0]);
          if (arg0) {
            let specObj: TsNode | undefined;
            if (arg0.kind === SK['ObjectLiteralExpression']) {
              specObj = arg0;
            } else if (arg0.kind === SK['Identifier'] && arg0.text) {
              if (!isParamName(arg0.text)) {
                specObj = objectConsts.get(arg0.text);
              }
            }
            if (specObj) {
              const cmdId = readObjString(specObj, 'id') ?? readObjString(specObj, 'name');
              const title =
                readObjString(specObj, 'title') ??
                readObjString(specObj, 'label') ??
                cmdId;
              const chord = readObjString(specObj, 'chord') ?? readObjString(specObj, 'shortcut');
              const door = readObjString(specObj, 'door');
              if (cmdId) {
                const loc = locOf(node);
                extraActions.push({
                  id: `action:command:${pkg}:${cmdId}`,
                  kind: 'action',
                  subtype: 'command',
                  package: pkg,
                  file: relPath,
                  line: loc.line,
                  label: title || cmdId,
                  action_name: cmdId,
                  scope: currentScope(),
                  ...(defaultView ? {view: defaultView} : {}),
                  ...(chord ? {chord} : {}),
                  ...(door ? {door} : {}),
                });
              }
            }
          }
        }
      }
    } else if (node.kind === SK['NewExpression']) {
      tryCreateFromExpr(node);
    } else if (node.kind === SK['TaggedTemplateExpression'] && node.tag && node.template) {
      const tagName =
        node.tag.kind === SK['Identifier'] ? node.tag.text : undefined;
      if (tagName === 'html') {
        const html = readTemplateText(node.template);
        if (html) extractHtmlTags(html, locOf(node.template).line, currentScope(), elements);
      }
    } else if (
      node.kind === SK['JsxOpeningElement'] ||
      node.kind === SK['JsxSelfClosingElement']
    ) {
      const rawTag = node.tagName?.text;
      if (rawTag && /^[a-z]/.test(rawTag)) {
        const el = createTrackedElement(rawTag, node);
        for (const attr of node.attributes?.properties ?? []) {
          if (attr.kind !== SK['JsxAttribute'] || !attr.name?.text) continue;
          const aName = attr.name.text;
          const init = attr.initializer;
          if (aName.startsWith('on') && aName.length > 2) {
            const ev = aName.slice(2).toLowerCase();
            if (ACTION_EVENTS.has(ev)) el.events.add(ev);
            continue;
          }
          let val: string | undefined;
          if (init?.kind === SK['StringLiteral']) {
            val = init.text;
          } else if (init?.kind === SK['JsxExpression']) {
            val = readString(init.expression);
          }
          applyAttr(el, aName, val, true);
        }
        if (node.kind === SK['JsxOpeningElement'] && node.parent?.children && !el.label) {
          const texts: string[] = [];
          for (const ch of node.parent.children) {
            if (ch.kind === SK['JsxText'] && ch.text) {
              const t = ch.text.replace(/\s+/g, ' ').trim();
              if (t) texts.push(t);
            }
          }
          if (texts.length > 0) el.label = texts.join(' ').slice(0, 80);
        }
      }
    }

    // Parents run first, so factory calls already claimed their own options.
    if (node.kind === SK['ObjectLiteralExpression']) tryDescriptor(node);

    ts.forEachChild(node, visit);

    if (pushedWrapper) activeWrapperStack.pop();
    if (pushedParams) paramStack.pop();
    if (pushedBindings) bindingStack.pop();
    if (pushedScope) scopeStack.pop();
  };
  visit(sf);

  // Materialize tracked elements into views, modals, and actions.
  const views: ViewEntry[] = [...extraViews];
  const modals: ModalEntry[] = [...extraModals];
  const actions: ActionEntry[] = [...extraActions];

  // Factories may wrap factories, so a template is completed before it is used.
  const inherited = new Set<MutableElement>();
  const inherit = (el: MutableElement): void => {
    if (inherited.has(el)) return;
    inherited.add(el);
    const tpl = el.factory?.template;
    if (!tpl || tpl === el) return;
    inherit(tpl);
    if (!el.action && tpl.action) {
      el.action = tpl.action;
      for (const v of tpl.actionVariants ?? []) el.actionVariants?.add(v);
    }
    if (!el.part && tpl.part) el.part = tpl.part;
    if (!el.role && tpl.role) el.role = tpl.role;
    if (tpl.hasHref) el.hasHref = true;
    for (const c of tpl.classes) el.classes.add(c);
    for (const ev of tpl.events) el.events.add(ev);
  };
  for (const el of elements) {
    // Skip the template element inside a fixed-tag helper when concrete call
    // sites were already emitted with their specific labels/actions.
    if (
      el.insideFixedWrapper &&
      el.insideFixedWrapper.callCount > 0 &&
      el.tag === el.insideFixedWrapper.fixedTag
    ) {
      continue;
    }

    inherit(el);

    const selectors = buildSelectors(el);
    const label = pickElementLabel(el);
    const explicitLabel = hasExplicitElementLabel(el);
    const slug = pickElementSlug(el);

    const modalSub = MODAL_TAGS.get(el.tag) ?? (el.role ? MODAL_ROLES.get(el.role) : undefined);
    if (modalSub) {
      modals.push({
        id: `modal:${modalSub}:${relPath}:${el.line}:${slug}`,
        kind: 'modal',
        subtype: modalSub,
        package: pkg,
        file: relPath,
        line: el.line,
        label,
        tag: el.tag,
        scope: el.scope,
        ...(defaultView ? {view: defaultView} : {}),
        ...(explicitLabel ? {} : {explicit_label: false}),
        ...(selectors ? {selectors} : {}),
      });
    }

    if (el.tag === 'imp-tabs' || el.role === 'tablist') {
      const tabs = [...el.tabs].sort(cmpStr);
      views.push({
        id: `view:tab_bar:${relPath}:${el.line}:${slug}`,
        kind: 'view',
        subtype: 'tab_bar',
        package: pkg,
        file: relPath,
        line: el.line,
        name: el.part || el.id || el.ariaLabel || el.varName || 'tabs',
        label,
        scope: el.scope,
        ...(defaultView ? {view: defaultView} : {}),
        ...(tabs.length > 0 ? {tabs} : {}),
        ...(selectors ? {selectors} : {}),
      });
    }

    const isHiddenInput = el.tag === 'input' && el.type === 'hidden';
    const isAnchorWithoutAction =
      el.tag === 'a' &&
      !el.hasHref &&
      el.events.size === 0 &&
      (!el.role || !INTERACTIVE_ROLES.has(el.role));
    const isInteractive =
      !isHiddenInput &&
      !isAnchorWithoutAction &&
      (el.tag === '' || Boolean(el.action) || INTERACTIVE_TAGS.has(el.tag) || (el.role !== undefined && INTERACTIVE_ROLES.has(el.role)));

    if (isInteractive) {
      const events = [...el.events].sort(cmpStr);
      const keys = [...el.keys].sort(cmpStr);
      const delegated = [...el.delegatedActions].sort(cmpStr);
      actions.push({
        id: `action:control:${relPath}:${el.line}:${el.tag || 'any'}:${slug}`,
        kind: 'action',
        subtype: 'control',
        package: pkg,
        file: relPath,
        line: el.line,
        label,
        ...(el.tag ? {tag: el.tag} : {}),
        scope: el.scope,
        ...(defaultView ? {view: defaultView} : {}),
        ...(el.action ? {action_name: el.action} : {}),
        ...(el.actionVariants && el.actionVariants.size > 1
          ? {action_variants: [...el.actionVariants].sort(cmpStr)}
          : {}),
        ...(events.length > 0 ? {events} : {}),
        ...(keys.length > 0 ? {keys} : {}),
        ...(delegated.length > 0 ? {delegated_actions: delegated} : {}),
        ...(explicitLabel ? {} : {explicit_label: false}),
        ...(selectors ? {selectors} : {}),
      });
    } else if (el.events.size > 0 && !modalSub) {
      const keys = [...el.keys].sort(cmpStr);
      const delegated = [...el.delegatedActions].sort(cmpStr);
      for (const ev of [...el.events].sort(cmpStr)) {
        actions.push({
          id: `action:event:${relPath}:${el.line}:${ev}:${slug}`,
          kind: 'action',
          subtype: 'event_binding',
          package: pkg,
          file: relPath,
          line: el.line,
          label: `${label} on ${ev}`,
          tag: el.tag,
          scope: el.scope,
          ...(defaultView ? {view: defaultView} : {}),
          events: [ev],
          ...(keys.length > 0 ? {keys} : {}),
          ...(delegated.length > 0 ? {delegated_actions: delegated} : {}),
          ...(el.varName ? {target: el.varName} : {}),
          ...(selectors ? {selectors} : {}),
        });
      }
    }
  }

  return {
    views,
    modals,
    actions,
    imports: [...new Set(imports)].sort(cmpStr),
    importedNames,
    wrappers: [...wrappers.values()],
    sinks: [...sinks.values()],
  };
}

// ---------------------------------------------------------------------------
// 3. Rust lexer & structural token parser (HTTP routes, RPC methods, cfg(test))
// ---------------------------------------------------------------------------

interface RustToken {
  readonly kind: 'ident' | 'str' | 'punct';
  readonly value: string;
  readonly line: number;
  readonly start: number;
  readonly end: number;
}

/**
 * Tokenizes Rust source, skipping line comments, nested block comments,
 * distinguishing char literals from lifetimes, and decoding normal/raw strings.
 */
function tokenizeRust(src: string): RustToken[] {
  const tokens: RustToken[] = [];
  const n = src.length;
  let i = 0;
  let line = 1;

  while (i < n) {
    const ch = src[i]!;
    if (ch === ' ' || ch === '\t' || ch === '\r') {
      i += 1;
      continue;
    }
    if (ch === '\n') {
      line += 1;
      i += 1;
      continue;
    }
    // Line comment
    if (ch === '/' && src[i + 1] === '/') {
      i += 2;
      while (i < n && src[i] !== '\n') i += 1;
      continue;
    }
    // Nested block comment
    if (ch === '/' && src[i + 1] === '*') {
      let depth = 1;
      i += 2;
      while (i < n && depth > 0) {
        if (src[i] === '/' && src[i + 1] === '*') {
          depth += 1;
          i += 2;
        } else if (src[i] === '*' && src[i + 1] === '/') {
          depth -= 1;
          i += 2;
        } else {
          if (src[i] === '\n') line += 1;
          i += 1;
        }
      }
      continue;
    }
    // Raw string: r"...", r#"..."#, br"...", br#"..."#, cr"..."
    if (
      (ch === 'r' && (src[i + 1] === '"' || src[i + 1] === '#')) ||
      ((ch === 'b' || ch === 'c') &&
        src[i + 1] === 'r' &&
        (src[i + 2] === '"' || src[i + 2] === '#'))
    ) {
      const start = i;
      const startLine = line;
      let j = ch === 'r' ? i + 1 : i + 2;
      let hashes = 0;
      while (j < n && src[j] === '#') {
        hashes += 1;
        j += 1;
      }
      if (src[j] === '"') {
        j += 1;
        const bodyStart = j;
        const closing = '"' + '#'.repeat(hashes);
        const closeIdx = src.indexOf(closing, j);
        const bodyEnd = closeIdx < 0 ? n : closeIdx;
        const end = closeIdx < 0 ? n : closeIdx + closing.length;
        line += countNewlines(src, start, end);
        tokens.push({
          kind: 'str',
          value: src.slice(bodyStart, bodyEnd),
          line: startLine,
          start,
          end,
        });
        i = end;
        continue;
      }
    }
    // Normal / byte / c string literal
    if (ch === '"' || ((ch === 'b' || ch === 'c') && src[i + 1] === '"')) {
      const start = i;
      const startLine = line;
      i = ch === '"' ? i + 1 : i + 2;
      let val = '';
      while (i < n && src[i] !== '"') {
        if (src[i] === '\\' && i + 1 < n) {
          const esc = src[i + 1]!;
          if (esc === '\n') line += 1;
          else if (esc === 'n') val += '\n';
          else if (esc === 't') val += '\t';
          else if (esc === 'r') val += '\r';
          else val += esc;
          i += 2;
          continue;
        }
        if (src[i] === '\n') line += 1;
        val += src[i]!;
        i += 1;
      }
      if (i < n && src[i] === '"') i += 1;
      tokens.push({kind: 'str', value: val, line: startLine, start, end: i});
      continue;
    }
    // Char literal vs lifetime ('a)
    if (ch === "'" || (ch === 'b' && src[i + 1] === "'")) {
      const q = ch === "'" ? i : i + 1;
      if (src[q + 1] === '\\') {
        let j = q + 3;
        while (j < n && src[j] !== "'" && src[j] !== '\n') j += 1;
        if (src[j] === "'") {
          i = j + 1;
          continue;
        }
      } else if (q + 2 < n && src[q + 2] === "'") {
        i = q + 3;
        continue;
      }
      // Lifetime token: skip apostrophe as punctuation.
      tokens.push({kind: 'punct', value: "'", line, start: i, end: q + 1});
      i = q + 1;
      continue;
    }
    // Raw identifier r#ident
    if (ch === 'r' && src[i + 1] === '#' && /[a-zA-Z_]/.test(src[i + 2] ?? '')) {
      const start = i;
      i += 2;
      while (i < n && /[a-zA-Z0-9_]/.test(src[i]!)) i += 1;
      tokens.push({kind: 'ident', value: src.slice(start + 2, i), line, start, end: i});
      continue;
    }
    // Identifier or number
    if (/[a-zA-Z0-9_]/.test(ch)) {
      const start = i;
      while (i < n && /[a-zA-Z0-9_]/.test(src[i]!)) i += 1;
      tokens.push({kind: 'ident', value: src.slice(start, i), line, start, end: i});
      continue;
    }
    // Two-char punctuation
    const two = src.slice(i, i + 2);
    if (two === '::' || two === '=>' || two === '->' || two === '==' || two === '!=') {
      tokens.push({kind: 'punct', value: two, line, start: i, end: i + 2});
      i += 2;
      continue;
    }
    tokens.push({kind: 'punct', value: ch, line, start: i, end: i + 1});
    i += 1;
  }
  return tokens;
}

function findMatchingDelim(
  tokens: readonly RustToken[],
  openIdx: number,
  open: string,
  close: string,
): number {
  let depth = 0;
  for (let i = openIdx; i < tokens.length; i += 1) {
    const t = tokens[i]!;
    if (t.kind !== 'punct') continue;
    if (t.value === open) depth += 1;
    else if (t.value === close) {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function splitTopLevelArgs(
  tokens: readonly RustToken[],
  from: number,
  to: number,
): Array<[number, number]> {
  const args: Array<[number, number]> = [];
  let depthP = 0;
  let depthB = 0;
  let depthC = 0;
  let start = from;
  for (let i = from; i < to; i += 1) {
    const t = tokens[i]!;
    if (t.kind === 'punct') {
      if (t.value === '(') depthP += 1;
      else if (t.value === ')') depthP -= 1;
      else if (t.value === '[') depthB += 1;
      else if (t.value === ']') depthB -= 1;
      else if (t.value === '{') depthC += 1;
      else if (t.value === '}') depthC -= 1;
      else if (t.value === ',' && depthP === 0 && depthB === 0 && depthC === 0) {
        if (i > start) args.push([start, i]);
        start = i + 1;
      }
    }
  }
  if (to > start) args.push([start, to]);
  return args;
}

function isTestAttribute(tokens: readonly RustToken[], openBracket: number, closeBracket: number): boolean {
  const inner = tokens
    .slice(openBracket + 1, closeBracket)
    .map((t) => t.value)
    .join('');
  return (
    inner === 'test' ||
    inner === 'tokio::test' ||
    inner.startsWith('tokio::test(') ||
    inner === 'cfg(test)' ||
    inner.startsWith('cfg(all(test,') ||
    inner.startsWith('cfg(any(test,')
  );
}

/** Splits Rust tokens into production tokens and inline `#[cfg(test)]` slices. */
function partitionRustTestBlocks(
  src: string,
  tokens: readonly RustToken[],
): {prod: RustToken[]; testBlocks: string[]} {
  const prod: RustToken[] = [];
  const testBlocks: string[] = [];
  let i = 0;
  while (i < tokens.length) {
    const t = tokens[i]!;
    if (
      t.kind === 'punct' &&
      t.value === '#' &&
      tokens[i + 1]?.kind === 'punct' &&
      tokens[i + 1]?.value === '['
    ) {
      const close = findMatchingDelim(tokens, i + 1, '[', ']');
      if (close > 0 && isTestAttribute(tokens, i + 1, close)) {
        const blockStart = t.start;
        let j = close + 1;
        // Skip any sibling attributes on the same item.
        while (
          tokens[j]?.kind === 'punct' &&
          tokens[j]?.value === '#' &&
          tokens[j + 1]?.kind === 'punct' &&
          tokens[j + 1]?.value === '['
        ) {
          const c2 = findMatchingDelim(tokens, j + 1, '[', ']');
          if (c2 < 0) break;
          j = c2 + 1;
        }
        // Advance to the item's terminating `{ ... }` or `;`.
        let blockEndIdx = j;
        while (j < tokens.length) {
          const tj = tokens[j]!;
          if (tj.kind === 'punct' && tj.value === '{') {
            const cb = findMatchingDelim(tokens, j, '{', '}');
            blockEndIdx = cb < 0 ? tokens.length - 1 : cb;
            break;
          }
          if (tj.kind === 'punct' && tj.value === ';') {
            blockEndIdx = j;
            break;
          }
          j += 1;
        }
        if (j >= tokens.length) blockEndIdx = tokens.length - 1;
        const endTok = tokens[blockEndIdx];
        if (endTok) {
          testBlocks.push(src.slice(blockStart, endTok.end));
        }
        i = blockEndIdx + 1;
        continue;
      }
    }
    prod.push(t);
    i += 1;
  }
  return {prod, testBlocks};
}

const AXUM_VERBS = new Set([
  'get',
  'post',
  'put',
  'patch',
  'delete',
  'head',
  'options',
  'trace',
  'any',
]);

const RPC_BUILDER_METHODS = new Map<string, 'unary' | 'stream' | 'notify'>([
  ['rpc_method', 'unary'],
  ['rpc_stream_method', 'stream'],
  ['rpc_notify_method', 'notify'],
]);

const RPC_CONST_NAME_RE = /^(?:[A-Z0-9_]*_)?(?:METHOD|RPC)_[A-Z0-9_]+$/;
const RPC_METHOD_VALUE_RE = /^[a-zA-Z0-9_.-]+(?:\/[a-zA-Z0-9_.-]+)*$/;
const NON_RPC_CONST_SUFFIX_RE = /_(?:VERSION|ENV|PATH|HEADER|PREFIX|SUFFIX|URL|KEY|DIR|FILE|TIMEOUT|MAX|MIN|LIMIT|PORT|HOST|NAME|TAG|KIND|ERROR|ERR|CODE|SCHEMA|TYPE|FORMAT)$/;

interface ParsedRustConst {
  readonly name: string;
  readonly value: string;
  readonly isPub: boolean;
  readonly line: number;
}

interface ParsedRustFile {
  readonly relPath: string;
  readonly pkg: string;
  readonly prod: readonly RustToken[];
  readonly consts: readonly ParsedRustConst[];
  readonly testBlocks: readonly string[];
}

function parseRustFilePass1(relPath: string, pkg: string, src: string): ParsedRustFile {
  const tokens = tokenizeRust(src);
  const {prod, testBlocks} = partitionRustTestBlocks(src, tokens);
  const consts: ParsedRustConst[] = [];

  for (let i = 0; i < prod.length; i += 1) {
    if (prod[i]!.kind !== 'ident' || prod[i]!.value !== 'const') continue;
    let isPub = false;
    if (i > 0 && prod[i - 1]!.kind === 'ident' && prod[i - 1]!.value === 'pub') {
      isPub = true;
    } else if (i >= 4 && prod[i - 1]!.value === ')') {
      // pub(crate) / pub(super)
      let k = i - 2;
      while (k > 0 && prod[k]!.value !== '(') k -= 1;
      if (k > 0 && prod[k - 1]!.value === 'pub') isPub = true;
    }
    const nameTok = prod[i + 1];
    if (!nameTok || nameTok.kind !== 'ident') continue;
    if (prod[i + 2]?.value !== ':') continue;
    // Scan until `=` (must contain `str` in type, e.g. `&str` or `&'static str`).
    let j = i + 3;
    let hasStrType = false;
    while (j < prod.length && j < i + 10 && prod[j]!.value !== '=' && prod[j]!.value !== ';') {
      if (prod[j]!.kind === 'ident' && prod[j]!.value === 'str') hasStrType = true;
      j += 1;
    }
    if (!hasStrType || prod[j]?.value !== '=') continue;
    const valTok = prod[j + 1];
    if (valTok?.kind === 'str' && prod[j + 2]?.value === ';') {
      consts.push({name: nameTok.value, value: valTok.value, isPub, line: nameTok.line});
    }
  }

  return {relPath, pkg, prod, consts, testBlocks};
}

function joinRoutePath(prefix: string, sub: string): string {
  if (!prefix) return sub;
  if (sub.startsWith('<')) return `${prefix.replace(/\/+$/, '')}/${sub}`;
  const p = prefix.replace(/\/+$/, '');
  const s = sub.startsWith('/') ? sub : `/${sub}`;
  return p + s || '/';
}

function parseAxumMethodChain(
  tokens: readonly RustToken[],
  from: number,
  to: number,
): Array<{method: string; handler: string}> {
  const out: Array<{method: string; handler: string}> = [];
  let i = from;
  // Allow optional path prefix like axum::routing::get(...)
  while (i < to) {
    const t = tokens[i]!;
    if (t.kind === 'ident' && tokens[i + 1]?.value === '::') {
      i += 2;
      continue;
    }
    if (t.kind === 'punct' && t.value === '.') {
      i += 1;
      continue;
    }
    if (t.kind === 'ident' && tokens[i + 1]?.value === '(') {
      const close = findMatchingDelim(tokens, i + 1, '(', ')');
      if (close < 0 || close >= to) break;
      if (AXUM_VERBS.has(t.value)) {
        const inner = tokens.slice(i + 2, close);
        let handler = '<closure>';
        if (inner.length > 0 && inner[0]!.kind === 'ident') {
          const pathParts: string[] = [];
          let k = 0;
          while (k < inner.length) {
            if (inner[k]!.kind === 'ident') {
              pathParts.push(inner[k]!.value);
              k += 1;
              if (inner[k]?.value === '::') {
                k += 1;
                continue;
              }
            }
            break;
          }
          if (k === inner.length && pathParts.length > 0) {
            handler = pathParts.join('::');
          }
        }
        out.push({method: t.value.toUpperCase(), handler});
      }
      i = close + 1;
      continue;
    }
    break;
  }
  return out;
}

function readRustArgExpr(
  tokens: readonly RustToken[],
  from: number,
  to: number,
): {literal?: string; ident?: string} {
  let i = from;
  if (tokens[i]?.value === '&') i += 1;
  if (to - i === 1 && tokens[i]!.kind === 'str') {
    return {literal: tokens[i]!.value};
  }
  // Simple identifier or qualified path `foo::BAR` (take trailing ident).
  const parts: string[] = [];
  let k = i;
  while (k < to) {
    if (tokens[k]!.kind === 'ident') {
      parts.push(tokens[k]!.value);
      k += 1;
      if (tokens[k]?.value === '::') {
        k += 1;
        continue;
      }
    }
    break;
  }
  if (k === to && parts.length > 0) {
    return {ident: parts[parts.length - 1]!};
  }
  return {};
}

function extractEndpointsFromRustFiles(files: readonly ParsedRustFile[]): EndpointEntry[] {
  const globalConsts = new Map<string, string>();
  const pkgConsts = new Map<string, Map<string, string>>();

  for (const f of files) {
    let pm = pkgConsts.get(f.pkg);
    if (!pm) {
      pm = new Map();
      pkgConsts.set(f.pkg, pm);
    }
    for (const c of f.consts) {
      if (!pm.has(c.name)) pm.set(c.name, c.value);
      if (c.isPub && !globalConsts.has(c.name)) globalConsts.set(c.name, c.value);
    }
  }

  const httpById = new Map<string, EndpointEntry>();
  const rpcById = new Map<string, EndpointEntry>();

  const upsertHttp = (entry: EndpointEntry): void => {
    const prev = httpById.get(entry.id);
    if (!prev) {
      httpById.set(entry.id, entry);
      return;
    }
    const loc = `${entry.file}:${entry.line}`;
    const also = [...new Set([...(prev.also_at ?? []), loc])].sort(cmpStr);
    httpById.set(entry.id, {...prev, also_at: also});
  };

  const upsertRpc = (entry: EndpointEntry): void => {
    const prev = rpcById.get(entry.id);
    if (!prev) {
      rpcById.set(entry.id, entry);
      return;
    }
    const mergedConsts = [
      ...new Set([...(prev.const_names ?? []), ...(entry.const_names ?? [])]),
    ].sort(cmpStr);
    const prevIsReg = prev.rpc_kind !== 'const';
    const nextIsReg = entry.rpc_kind !== 'const';
    const primary = !prevIsReg && nextIsReg ? entry : prev;
    const secondary = primary === entry ? prev : entry;
    const secLoc = `${secondary.file}:${secondary.line}`;
    const primLoc = `${primary.file}:${primary.line}`;
    const also = [
      ...new Set([
        ...(prev.also_at ?? []),
        ...(entry.also_at ?? []),
        ...(secLoc !== primLoc ? [secLoc] : []),
      ]),
    ].sort(cmpStr);
    rpcById.set(entry.id, {
      ...primary,
      ...(mergedConsts.length > 0 ? {const_names: mergedConsts} : {}),
      ...(also.length > 0 ? {also_at: also} : {}),
    });
  };

  for (const f of files) {
    const fileConsts = new Map<string, string>();
    for (const c of f.consts) fileConsts.set(c.name, c.value);
    const resolveConst = (name: string): string | undefined =>
      fileConsts.get(name) ?? pkgConsts.get(f.pkg)?.get(name) ?? globalConsts.get(name);

    const {prod} = f;

    // Collect `let <var> = ...;` token ranges and `.nest("/prefix", <var>)` prefixes.
    const letRanges: Array<{name: string; from: number; to: number}> = [];
    const nestPrefixByVar = new Map<string, string>();
    const inlineNestRanges: Array<{prefix: string; from: number; to: number}> = [];

    for (let i = 0; i < prod.length; i += 1) {
      if (prod[i]!.kind === 'ident' && prod[i]!.value === 'let') {
        let j = i + 1;
        if (prod[j]?.value === 'mut') j += 1;
        const vTok = prod[j];
        if (vTok?.kind === 'ident') {
          let k = j + 1;
          while (k < prod.length && k < j + 12 && prod[k]!.value !== '=' && prod[k]!.value !== ';') {
            k += 1;
          }
          if (prod[k]?.value === '=') {
            let depth = 0;
            let end = k + 1;
            while (end < prod.length) {
              const tv = prod[end]!.value;
              if (prod[end]!.kind === 'punct') {
                if (tv === '(' || tv === '[' || tv === '{') depth += 1;
                else if (tv === ')' || tv === ']' || tv === '}') {
                  if (depth === 0) break;
                  depth -= 1;
                } else if (tv === ';' && depth === 0) break;
              }
              end += 1;
            }
            letRanges.push({name: vTok.value, from: k + 1, to: end});
          }
        }
      }
      if (
        prod[i]!.value === '.' &&
        prod[i + 1]?.kind === 'ident' &&
        (prod[i + 1]!.value === 'nest' || prod[i + 1]!.value === 'nest_service') &&
        prod[i + 2]?.value === '('
      ) {
        const close = findMatchingDelim(prod, i + 2, '(', ')');
        if (close > 0) {
          const args = splitTopLevelArgs(prod, i + 3, close);
          if (args.length === 2) {
            const pExpr = readRustArgExpr(prod, args[0]![0], args[0]![1]);
            const prefix = pExpr.literal ?? (pExpr.ident ? resolveConst(pExpr.ident) : undefined);
            if (prefix && prefix.startsWith('/')) {
              const rExpr = readRustArgExpr(prod, args[1]![0], args[1]![1]);
              if (rExpr.ident) {
                nestPrefixByVar.set(rExpr.ident, prefix);
              } else {
                inlineNestRanges.push({prefix, from: args[1]![0], to: args[1]![1]});
              }
            }
          }
        }
      }
    }

    const prefixAt = (idx: number): string => {
      let pref = '';
      for (const lr of letRanges) {
        if (idx >= lr.from && idx < lr.to) {
          const np = nestPrefixByVar.get(lr.name);
          if (np) pref = joinRoutePath(pref, np);
        }
      }
      for (const nr of inlineNestRanges) {
        if (idx >= nr.from && idx < nr.to) {
          pref = joinRoutePath(pref, nr.prefix);
        }
      }
      return pref;
    };

    // Scan for .route / .route_service and .rpc_*_method calls.
    for (let i = 0; i < prod.length; i += 1) {
      if (prod[i]!.value !== '.' || prod[i + 1]?.kind !== 'ident' || prod[i + 2]?.value !== '(') {
        continue;
      }
      const mTok = prod[i + 1]!;
      if (mTok.value === 'route' || mTok.value === 'route_service') {
        const close = findMatchingDelim(prod, i + 2, '(', ')');
        if (close < 0) continue;
        const args = splitTopLevelArgs(prod, i + 3, close);
        if (args.length !== 2) continue;
        const pExpr = readRustArgExpr(prod, args[0]![0], args[0]![1]);
        const resolvedConst = pExpr.ident ? resolveConst(pExpr.ident) : undefined;
        const rawPath = pExpr.literal ?? resolvedConst ?? (pExpr.ident ? `<${pExpr.ident}>` : undefined);
        if (!rawPath) continue;
        const dynamicPath = !pExpr.literal && !resolvedConst;
        const fullPath = joinRoutePath(prefixAt(i), rawPath);
        const methods =
          mTok.value === 'route_service'
            ? [{method: 'ANY', handler: readRustArgExpr(prod, args[1]![0], args[1]![1]).ident ?? '<service>'}]
            : parseAxumMethodChain(prod, args[1]![0], args[1]![1]);
        if (methods.length === 0) continue;
        for (const mh of methods) {
          upsertHttp({
            id: `endpoint:http:${f.pkg}:${mh.method}:${fullPath}`,
            kind: 'endpoint',
            subtype: 'http',
            package: f.pkg,
            file: f.relPath,
            line: mTok.line,
            label: `${mh.method} ${fullPath}`,
            method: mh.method,
            path: fullPath,
            handler: mh.handler,
            ...(resolvedConst && pExpr.ident ? {const_names: [pExpr.ident]} : {}),
            ...(dynamicPath ? {dynamic_path: true} : {}),
          });
        }
      } else if (RPC_BUILDER_METHODS.has(mTok.value)) {
        const rpcKind = RPC_BUILDER_METHODS.get(mTok.value)!;
        const close = findMatchingDelim(prod, i + 2, '(', ')');
        if (close < 0) continue;
        const args = splitTopLevelArgs(prod, i + 3, close);
        if (args.length < 2) continue;
        const nExpr = readRustArgExpr(prod, args[0]![0], args[0]![1]);
        const resolvedConst = nExpr.ident ? resolveConst(nExpr.ident) : undefined;
        const methodName = nExpr.literal ?? resolvedConst ?? nExpr.ident;
        if (!methodName) continue;
        upsertRpc({
          id: `endpoint:rpc:${f.pkg}:${methodName}`,
          kind: 'endpoint',
          subtype: 'rpc',
          package: f.pkg,
          file: f.relPath,
          line: mTok.line,
          label: `RPC ${methodName}`,
          method: 'RPC',
          path: methodName,
          rpc_kind: rpcKind,
          ...(nExpr.ident ? {const_names: [nExpr.ident]} : {}),
        });
      }
    }

    // Also include public METHOD_* / RPC_* string constants.
    for (const c of f.consts) {
      if (!c.isPub) continue;
      if (!RPC_CONST_NAME_RE.test(c.name)) continue;
      if (NON_RPC_CONST_SUFFIX_RE.test(c.name)) continue;
      if (!RPC_METHOD_VALUE_RE.test(c.value)) continue;
      // For RPC_* (without METHOD_), require namespace separator (`/` or `.`) to avoid noise.
      if (!c.name.includes('METHOD_') && !c.value.includes('/') && !c.value.includes('.')) {
        continue;
      }
      upsertRpc({
        id: `endpoint:rpc:${f.pkg}:${c.value}`,
        kind: 'endpoint',
        subtype: 'rpc',
        package: f.pkg,
        file: f.relPath,
        line: c.line,
        label: `RPC ${c.value}`,
        method: 'RPC',
        path: c.value,
        rpc_kind: 'const',
        const_names: [c.name],
      });
    }
  }

  return [...httpById.values(), ...rpcById.values()];
}

// ---------------------------------------------------------------------------
// 4. File discovery, deduplication, and deterministic orchestration
// ---------------------------------------------------------------------------

function compareEntries(a: SurfaceBase, b: SurfaceBase): number {
  return (
    cmpStr(a.package, b.package) ||
    cmpStr(a.file, b.file) ||
    a.line - b.line ||
    cmpStr(a.id, b.id)
  );
}

function disambiguateIds<T extends SurfaceBase>(items: readonly T[]): T[] {
  const sorted = [...items].sort(compareEntries);
  const seen = new Map<string, number>();
  return sorted.map((item) => {
    const count = (seen.get(item.id) ?? 0) + 1;
    seen.set(item.id, count);
    if (count === 1) return item;
    return {...item, id: `${item.id}#${count}`};
  });
}

function mergeByIdWithMirrors<T extends SurfaceBase>(
  items: readonly T[],
  useAlsoAt = false,
): T[] {
  const byId = new Map<string, T>();
  for (const item of items) {
    const prev = byId.get(item.id);
    if (!prev) {
      byId.set(item.id, item);
      continue;
    }
    // Prefer top-level plugin.toml over mirrored ui/plugin.toml.
    const prevIsUiMirror = prev.file.endsWith('/ui/plugin.toml');
    const nextIsUiMirror = item.file.endsWith('/ui/plugin.toml');
    const primary = prevIsUiMirror && !nextIsUiMirror ? item : prev;
    const secondary = primary === item ? prev : item;
    const ref = useAlsoAt ? `${secondary.file}:${secondary.line}` : secondary.file;
    const primRef = useAlsoAt ? `${primary.file}:${primary.line}` : primary.file;
    if (ref === primRef) continue;
    if (useAlsoAt) {
      const also = [...new Set([...(prev.also_at ?? []), ...(item.also_at ?? []), ref])].sort(cmpStr);
      byId.set(item.id, {...primary, also_at: also});
    } else {
      const mirrors = [...new Set([...(prev.mirrors ?? []), ...(item.mirrors ?? []), ref])].sort(cmpStr);
      byId.set(item.id, {...primary, mirrors});
    }
  }
  return [...byId.values()];
}

function walkFiles(
  root: string,
  startDir: string,
  isImpromptu: boolean,
  skipDownstream: boolean,
): {manifests: string[]; tsFiles: string[]; rsFiles: string[]} {
  const manifests: string[] = [];
  const tsFiles: string[] = [];
  const rsFiles: string[] = [];

  const recurse = (dir: string): void => {
    let entries;
    try {
      entries = readdirSync(dir, {withFileTypes: true});
    } catch {
      return;
    }
    entries.sort((a, b) => cmpStr(a.name, b.name));
    for (const ent of entries) {
      if (ent.name.startsWith('.')) continue;
      if (ent.isSymbolicLink()) continue;
      const full = join(dir, ent.name);
      const rel = toPosix(relative(root, full));
      if (ent.isDirectory()) {
        if (IGNORED_WALK_DIRS.has(ent.name)) continue;
        if (ent.name === 'tests' || ent.name === '__tests__' || ent.name === 'test') continue;
        if (dir === root && skipDownstream && isDownstreamStackDir(root, ent.name)) continue;
        if (isImpromptu) {
          if (
            rel === 'tools' ||
            rel === 'specs' ||
            rel === 'skills' ||
            rel === 'clients/mobile' ||
            rel === 'clients/web/gallery' ||
            rel === 'clients/web/scripts' ||
            rel === 'clients/web/tools' ||
            rel === 'clients/web/skills' ||
            (rel.endsWith('/skills') && rel !== 'packages/skills') ||
            (rel.endsWith('/scripts') && rel !== 'packages/scripts')
          ) {
            continue;
          }
        }
        recurse(full);
        continue;
      }
      if (!ent.isFile()) continue;
      if (isTestFilePath(rel)) continue;
      if (ent.name === 'plugin.toml') {
        manifests.push(rel);
        continue;
      }
      if (ent.name.endsWith('.d.ts')) continue;
      const ext = extname(ent.name).toLowerCase();
      if (ext === '.ts' || ext === '.tsx' || ext === '.js' || ext === '.jsx' || ext === '.mjs') {
        if (isImpromptu) {
          const inWebUi =
            rel.startsWith('clients/web/components/') ||
            rel.startsWith('clients/web/core/') ||
            rel.startsWith('clients/web/shell/');
          const inPkgUi = /^packages\/[^/]+\/ui\//.test(rel) || rel.startsWith('agent/ui/');
          if (!inWebUi && !inPkgUi) continue;
        }
        tsFiles.push(rel);
      } else if (ext === '.rs') {
        rsFiles.push(rel);
      }
    }
  };

  recurse(startDir);
  manifests.sort(cmpStr);
  tsFiles.sort(cmpStr);
  rsFiles.sort(cmpStr);
  return {manifests, tsFiles, rsFiles};
}

function resolveImportPath(
  root: string,
  fromRel: string,
  spec: string,
): string | undefined {
  let base: string | undefined;
  if (spec.startsWith('./') || spec.startsWith('../')) {
    base = resolve(root, dirname(fromRel), spec);
  } else if (spec.startsWith('@imp/core/')) {
    base = resolve(root, 'clients/web/core', spec.slice('@imp/core/'.length));
  } else if (spec.startsWith('@imp/components/')) {
    base = resolve(root, 'clients/web/components', spec.slice('@imp/components/'.length));
  } else if (spec.startsWith('@imp/theme/')) {
    base = resolve(root, 'clients/web/theme', spec.slice('@imp/theme/'.length));
  } else if (spec === '@imp/theme') {
    base = resolve(root, 'clients/web/theme/index.ts');
  }
  if (!base) return undefined;
  const relBase = toPosix(relative(root, base));
  if (relBase.startsWith('..')) return undefined;
  if (relBase.endsWith('.js')) {
    const tsCand = relBase.slice(0, -3) + '.ts';
    if (existsSync(join(root, tsCand))) return tsCand;
  }
  if (existsSync(join(root, relBase)) && statSync(join(root, relBase)).isFile()) {
    return relBase;
  }
  for (const ext of ['.ts', '.tsx', '.js', '.jsx', '/index.ts']) {
    const cand = relBase + ext;
    if (existsSync(join(root, cand))) return cand;
  }
  return undefined;
}

/** Extracts the complete deterministic map for a repo or `--scope`. */
export function extractSurface(opts: ExtractOptions): ExtractResult {
  const repoRoot = resolve(opts.repoRoot);
  let effectiveRoot = repoRoot;
  let scanDir = repoRoot;
  let isExternalScope = false;
  let scopeRel = '.';

  if (opts.scope && opts.scope.trim()) {
    const raw = opts.scope.trim();
    const cand = isAbsolute(raw) ? resolve(raw) : resolve(repoRoot, raw);
    const cwdCand = !existsSync(cand) && !isAbsolute(raw) ? resolve(process.cwd(), raw) : cand;
    if (!existsSync(cwdCand) || !statSync(cwdCand).isDirectory()) {
      throw new Error(`--scope directory does not exist: ${raw}`);
    }
    const relToRepo = toPosix(relative(repoRoot, cwdCand));
    if (relToRepo === '' || relToRepo === '.') {
      scanDir = repoRoot;
      scopeRel = '.';
    } else if (!relToRepo.startsWith('..') && !isAbsolute(relToRepo)) {
      scanDir = cwdCand;
      scopeRel = relToRepo;
    } else {
      effectiveRoot = cwdCand;
      scanDir = cwdCand;
      isExternalScope = true;
      scopeRel = basename(cwdCand) || '.';
    }
  }

  const isImpromptu = isImpromptuLayout(effectiveRoot);
  const skipDownstream = isImpromptu && scanDir === effectiveRoot;
  const {manifests, tsFiles, rsFiles} = walkFiles(
    effectiveRoot,
    scanDir,
    isImpromptu,
    skipDownstream,
  );

  const rawManifestViews: ViewEntry[] = [];
  const rawManifestEndpoints: EndpointEntry[] = [];
  const rawCommands: ActionEntry[] = [];
  const rawShortcuts: ActionEntry[] = [];

  for (const rel of manifests) {
    const pkg = inferPackage(rel, isImpromptu);
    const src = readFileSync(join(effectiveRoot, rel), 'utf8');
    const ext = extractFromPluginToml(rel, pkg, src);
    rawManifestViews.push(...ext.views);
    rawManifestEndpoints.push(...ext.endpoints);
    for (const a of ext.actions) {
      if (a.subtype === 'command') rawCommands.push(a);
      else rawShortcuts.push(a);
    }
  }

  const manifestViews = mergeByIdWithMirrors(rawManifestViews);
  const manifestEndpoints = mergeByIdWithMirrors(rawManifestEndpoints);

  // Map each package to its declared page IDs so modals/actions inherit owning view.
  const pagesByPkg = new Map<string, string[]>();
  const knownPageIds = new Set<string>();
  for (const v of manifestViews) {
    if (v.subtype === 'page') {
      knownPageIds.add(v.name);
      const list = pagesByPkg.get(v.package) ?? [];
      list.push(v.name);
      pagesByPkg.set(v.package, list);
    }
  }

  const inferDefaultView = (pkg: string, rel: string): string | undefined => {
    const pages = pagesByPkg.get(pkg);
    if (!pages || pages.length === 0) return undefined;
    if (pages.length === 1) return pages[0];
    const stem = basename(rel, extname(rel)).toLowerCase();
    for (const p of [...pages].sort(cmpStr)) {
      if (stem === p || stem.startsWith(`${p}_`) || stem.includes(`_${p}`)) return p;
    }
    return undefined;
  };

  const tsViews: ViewEntry[] = [];
  const tsModals: ModalEntry[] = [];
  const tsActions: ActionEntry[] = [];
  const importsByFile = new Map<string, readonly string[]>();

  if (tsFiles.length > 0) {
    const ts = opts.ts ?? loadTypeScript(repoRoot, opts.tscPath);
    const srcByFile = new Map<string, string>();
    const runFile = (rel: string, imported?: ImportedFactories): TsExtract => {
      const pkg = inferPackage(rel, isImpromptu);
      let src = srcByFile.get(rel);
      if (src === undefined) {
        src = readFileSync(join(effectiveRoot, rel), 'utf8');
        srcByFile.set(rel, src);
      }
      return extractFromTypeScript(
        ts,
        rel,
        pkg,
        src,
        inferDefaultView(pkg, rel),
        knownPageIds,
        imported,
      );
    };
    // DOM factories are often imported from a sibling module, so resolve them
    // across files first and re-run only files that import one.
    const firstPass = new Map<string, TsExtract>();
    for (const rel of tsFiles) firstPass.set(rel, runFile(rel));
    const importedFor = (rel: string): ImportedFactories | undefined => {
      const wrappers = new Map<string, WrapperSpec>();
      const sinks = new Map<string, ActionSinkSpec>();
      for (const imp of firstPass.get(rel)!.importedNames) {
        const target = resolveImportPath(effectiveRoot, rel, imp.spec);
        const dep = target ? firstPass.get(target) : undefined;
        if (!dep) continue;
        for (const w of dep.wrappers) {
          const local = imp.names.get(w.name);
          if (local) {
            const {node: _node, ...rest} = w;
            wrappers.set(local, {...rest, name: local});
          }
        }
        for (const k of dep.sinks) {
          const local = imp.names.get(k.name);
          if (local) sinks.set(local, {...k, name: local});
        }
      }
      return wrappers.size + sinks.size > 0 ? {wrappers, sinks} : undefined;
    };
    for (const rel of tsFiles) {
      const imported = importedFor(rel);
      const ext = imported ? runFile(rel, imported) : firstPass.get(rel)!;
      tsViews.push(...ext.views);
      tsModals.push(...ext.modals);
      for (const a of ext.actions) {
        if (a.subtype === 'command') rawCommands.push(a);
        else tsActions.push(a);
      }
      const resolvedImports: string[] = [];
      for (const spec of ext.imports) {
        const target = resolveImportPath(effectiveRoot, rel, spec);
        if (target && !resolvedImports.includes(target)) resolvedImports.push(target);
      }
      if (resolvedImports.length > 0) {
        importsByFile.set(rel, resolvedImports.sort(cmpStr));
      }
    }
  }

  const parsedRust: ParsedRustFile[] = [];
  const inlineRustTests: InlineRustTestBlock[] = [];
  for (const rel of rsFiles) {
    const pkg = inferPackage(rel, isImpromptu);
    const src = readFileSync(join(effectiveRoot, rel), 'utf8');
    // Fast pre-check avoids tokenizing huge Rust files with zero routes/RPCs/consts/tests.
    if (
      !src.includes('.route') &&
      !src.includes('.nest') &&
      !src.includes('rpc_method') &&
      !src.includes('rpc_stream_method') &&
      !src.includes('rpc_notify_method') &&
      !src.includes('const ') &&
      !src.includes('#[test]') &&
      !src.includes('cfg(test)') &&
      !src.includes('tokio::test')
    ) {
      continue;
    }
    const parsed = parseRustFilePass1(rel, pkg, src);
    parsedRust.push(parsed);
    if (parsed.testBlocks.length > 0) {
      inlineRustTests.push({
        file: rel,
        package: pkg,
        content: parsed.testBlocks.join('\n'),
      });
    }
  }
  const rustEndpoints = extractEndpointsFromRustFiles(parsedRust);

  // Link Rust string constants (e.g. TOOL_VIEW_CLASS_LIST = "view_class_list")
  // onto matching plugin.toml [[tools]] endpoints in the same package.
  const constNamesByPkgAndVal = new Map<string, Set<string>>();
  for (const rf of parsedRust) {
    for (const c of rf.consts) {
      if (!c.value || c.value.length > 128) continue;
      const key = `${rf.pkg}\0${c.value}`;
      const set = constNamesByPkgAndVal.get(key) ?? new Set<string>();
      set.add(c.name);
      constNamesByPkgAndVal.set(key, set);
    }
  }
  const linkedManifestEndpoints = manifestEndpoints.map((ep) => {
    if (ep.subtype !== 'tool') return ep;
    const names = constNamesByPkgAndVal.get(`${ep.package}\0${ep.path}`);
    if (!names || names.size === 0) return ep;
    return {...ep, const_names: [...names].sort(cmpStr)};
  });

  const mergedCommands = mergeByIdWithMirrors(rawCommands, true);
  const mergedShortcuts = mergeByIdWithMirrors(rawShortcuts);

  const views = disambiguateIds([...manifestViews, ...tsViews]);
  const modals = disambiguateIds(tsModals);
  const endpoints = disambiguateIds([...linkedManifestEndpoints, ...rustEndpoints]);
  const actions = disambiguateIds([...mergedCommands, ...mergedShortcuts, ...tsActions]);

  const map: MapReport = {
    schema_version: MAP_SCHEMA_VERSION,
    scope: scopeRel,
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

  return {
    map,
    effectiveRoot,
    isExternalScope,
    scopeRel,
    inlineRustTests,
    importsByFile,
  };
}
