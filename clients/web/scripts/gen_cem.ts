#!/usr/bin/env node
// Deterministic zero-dependency Custom Elements Manifest v2.1.0 + /llms.txt generator
// for Impromptu UI (clients/web/SPEC.md).
//
// Auto-discovers all shipped v2 Light-DOM components (paired clients/web/components/<name>.{ts,css}),
// the 44 public semantic --imp-* tokens (clients/web/theme/theme.ts), and all @imp/core modules,
// excluding dev-only clients/web/gallery/* sources. Zero timestamps.
//
// Runtime: Node.js >= 22.18 (native erasable-TypeScript execution; 0 enum/namespace/parameter
// properties, matching .github/workflows/ci.yml node-version: '22'). Standalone script outside
// the browser-DOM root tsconfig.json (imports node:fs/node:path/node:url).

import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import {dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';

export const CEM_SCHEMA_VERSION = '2.1.0';
export const LLMS_TXT_MAX_BYTES = 16 * 1024;

export interface CemTypeRef {
  readonly text: string;
}

export interface CemAttribute {
  readonly name: string;
  readonly type?: CemTypeRef;
  readonly default?: string;
  readonly fieldName?: string;
}

export interface CemParameter {
  readonly name: string;
  readonly type?: CemTypeRef;
  readonly default?: string;
  readonly optional?: boolean;
  readonly rest?: boolean;
}

export interface CemFieldMember {
  readonly kind: 'field';
  readonly name: string;
  readonly privacy: 'public';
  readonly readonly?: boolean;
  readonly type?: CemTypeRef;
  readonly default?: string;
  readonly attribute?: string;
  readonly reflects?: boolean;
}

export interface CemMethodMember {
  readonly kind: 'method';
  readonly name: string;
  readonly privacy: 'public';
  readonly parameters?: readonly CemParameter[];
  readonly return?: {readonly type: CemTypeRef};
}

export type CemMember = CemFieldMember | CemMethodMember;

export interface CemEvent {
  readonly name: string;
  readonly type: CemTypeRef;
}

export interface CemSlot {
  readonly name: string;
  readonly description: string;
}

export interface CemDrivableCommand {
  readonly id: string;
  readonly door?: string;
  readonly capabilities?: readonly string[];
  readonly title?: string;
  readonly description?: string;
}

export interface CemDrivableInfo {
  readonly registered: boolean;
  readonly kind?: string;
  readonly commands: readonly CemDrivableCommand[];
}

export interface CemCustomMetadata {
  readonly stylesheet: string;
  readonly cssLayer: string | null;
  readonly cssScope: string | null;
  readonly drivable: CemDrivableInfo;
  readonly fixture?: string;
}

export interface CemDeclaration {
  readonly kind: 'class';
  readonly description: string;
  readonly name: string;
  readonly superclass: {readonly name: string; readonly module?: string};
  readonly tagName: string;
  readonly customElement: true;
  readonly attributes?: readonly CemAttribute[];
  readonly members?: readonly CemMember[];
  readonly events?: readonly CemEvent[];
  readonly slots?: readonly CemSlot[];
  readonly cssParts?: readonly {readonly name: string}[];
  readonly custom: CemCustomMetadata;
}

export interface CemExport {
  readonly kind: 'js' | 'custom-element-definition';
  readonly name: string;
  readonly declaration: {readonly name: string; readonly module: string};
}

export interface CemModule {
  readonly kind: 'javascript-module';
  readonly path: string;
  readonly declarations: readonly CemDeclaration[];
  readonly exports: readonly CemExport[];
}

export interface CustomElementsManifest {
  readonly schemaVersion: '2.1.0';
  readonly readme: string;
  readonly modules: readonly CemModule[];
}

export interface GeneratedCemBundle {
  readonly cem: CustomElementsManifest;
  readonly cemJson: string;
  readonly llmsTxt: string;
  readonly componentCount: number;
  readonly tokenCount: number;
  readonly coreModuleCount: number;
}

interface ObjectEntry {
  readonly key?: string;
  readonly value?: string;
  readonly spread?: string;
}

interface ModuleConstants {
  readonly constStrings: ReadonlyMap<string, string>;
  readonly constArrays: ReadonlyMap<string, readonly string[]>;
  readonly constObjKeys: ReadonlyMap<string, readonly string[]>;
  readonly constObjects: ReadonlyMap<string, ReadonlyMap<string, string>>;
}

interface PropSpecInfo {
  readonly prop: string;
  readonly attr: string;
  readonly typeText: string;
  readonly defaultText: string | undefined;
  readonly reflects: boolean;
}

interface AnalyzedComponent {
  readonly stem: string;
  readonly tagName: string;
  readonly className: string;
  readonly modulePath: string;
  readonly cssRelPath: string;
  readonly description: string;
  readonly attributes: readonly CemAttribute[];
  readonly fields: readonly CemFieldMember[];
  readonly methods: readonly CemMethodMember[];
  readonly events: readonly CemEvent[];
  readonly slots: readonly CemSlot[];
  readonly drivable: CemDrivableInfo;
  readonly cemModule: CemModule;
}

interface ThemeSummary {
  readonly tokens: readonly string[];
  readonly builtinThemes: readonly string[];
}

interface CoreModuleSummary {
  readonly path: string;
  readonly description: string;
  readonly exports: readonly string[];
}

const LIFECYCLE_METHODS: ReadonlySet<string> = new Set([
  'constructor',
  'connectedCallback',
  'disconnectedCallback',
  'connectedMoveCallback',
  'adoptedCallback',
  'attributeChangedCallback',
  'formAssociatedCallback',
  'formDisabledCallback',
  'formResetCallback',
  'formStateRestoreCallback',
]);

// Light-DOM inline/flow elements that keep arbitrary default text/element children in place
// without calling `slotChildren(this)` or writing `[data-slot="default"]`. New components can
// declare default slots structurally via `slotChildren(this)`, `data-slot="default"`, `:scope >
// :not([data-part...])` CSS rules, or a `@slot - ...` JSDoc tag (zero list edits required).
const DEFAULT_SLOT_COMPONENTS: ReadonlySet<string> = new Set([
  'badge',
  'button',
  'callout',
  'checkbox',
  'chip',
  'confirm_gate',
  'dialog',
  'drawer',
  'error_boundary',
  'field',
  'form',
  'grid',
  'kbd',
  'menu',
  'message',
  'pane',
  'popover',
  'scroll',
  'section',
  'select',
  'sheet',
  'shell',
  'split',
  'stack',
  'state_card',
  'statusbar',
  'switch',
  'tabs',
  'toolbar',
  'tooltip',
]);

const asciiCmp = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);
const propToAttr = (prop: string): string =>
  prop.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
const attrToProp = (attr: string): string =>
  attr.replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
const normalizeWs = (s: string): string => s.replace(/\s+/g, ' ').trim();
const cleanTypeText = (raw: string): string =>
  normalizeWs(raw)
    .replace(/^\|\s*/, '')
    .replace(/;$/, '')
    .trim();

function copyTemplate(src: string, start: number, out: string[]): number {
  const n = src.length;
  let i = start;
  out.push(src[i++]!);
  while (i < n) {
    const c = src[i]!;
    if (c === '\\' && i + 1 < n) {
      out.push(c, src[i + 1]!);
      i += 2;
      continue;
    }
    if (c === '`') {
      out.push(c);
      return i + 1;
    }
    if (c === '$' && src[i + 1] === '{') {
      out.push('$', '{');
      i += 2;
      let depth = 1;
      while (i < n && depth > 0) {
        const ec = src[i]!;
        const ec2 = src[i + 1];
        if (ec === '/' && ec2 === '/') {
          while (i < n && src[i] !== '\n') {
            out.push(' ');
            i++;
          }
          continue;
        }
        if (ec === '/' && ec2 === '*') {
          out.push(' ', ' ');
          i += 2;
          while (i < n && !(src[i] === '*' && src[i + 1] === '/')) {
            out.push(src[i] === '\n' ? '\n' : ' ');
            i++;
          }
          if (i < n) {
            out.push(' ', ' ');
            i += 2;
          }
          continue;
        }
        if (ec === "'" || ec === '"') {
          out.push(ec);
          i++;
          while (i < n && src[i] !== ec) {
            if (src[i] === '\\' && i + 1 < n) {
              out.push(src[i]!, src[i + 1]!);
              i += 2;
              continue;
            }
            out.push(src[i++]!);
          }
          if (i < n) out.push(src[i++]!);
          continue;
        }
        if (ec === '`') {
          i = copyTemplate(src, i, out);
          continue;
        }
        if (ec === '{') depth++;
        else if (ec === '}') depth--;
        out.push(ec);
        i++;
      }
      continue;
    }
    out.push(c);
    i++;
  }
  return i;
}

/** Replaces comments with spaces while preserving strings, templates, regexes, and newlines. */
function stripComments(src: string): string {
  const out: string[] = [];
  const n = src.length;
  let i = 0;
  let prev = '';
  const canStartRegex = (ch: string): boolean =>
    ch === '' || '([{:;,=!?&|+-~^%<>'.includes(ch);

  while (i < n) {
    const c = src[i]!;
    const c2 = src[i + 1];
    if (c === '/' && c2 === '/') {
      while (i < n && src[i] !== '\n') {
        out.push(' ');
        i++;
      }
      continue;
    }
    if (c === '/' && c2 === '*') {
      out.push(' ', ' ');
      i += 2;
      while (i < n && !(src[i] === '*' && src[i + 1] === '/')) {
        out.push(src[i] === '\n' ? '\n' : ' ');
        i++;
      }
      if (i < n) {
        out.push(' ', ' ');
        i += 2;
      }
      continue;
    }
    if (c === "'" || c === '"') {
      out.push(c);
      i++;
      while (i < n && src[i] !== c) {
        if (src[i] === '\\' && i + 1 < n) {
          out.push(src[i]!, src[i + 1]!);
          i += 2;
          continue;
        }
        out.push(src[i++]!);
      }
      if (i < n) out.push(src[i++]!);
      prev = c;
      continue;
    }
    if (c === '`') {
      i = copyTemplate(src, i, out);
      prev = '`';
      continue;
    }
    if (c === '/' && c2 !== '/' && c2 !== '*' && canStartRegex(prev)) {
      let j = i + 1;
      let inClass = false;
      let ok = false;
      while (j < n && src[j] !== '\n') {
        const rc = src[j]!;
        if (rc === '\\' && j + 1 < n) {
          j += 2;
          continue;
        }
        if (rc === '[') inClass = true;
        else if (rc === ']') inClass = false;
        else if (rc === '/' && !inClass) {
          ok = j > i + 1;
          j++;
          while (j < n && /[a-z]/i.test(src[j]!)) j++;
          break;
        }
        j++;
      }
      if (ok) {
        out.push(src.slice(i, j));
        i = j;
        prev = '/';
        continue;
      }
    }
    out.push(c);
    if (!/\s/.test(c)) prev = c;
    i++;
  }
  return out.join('');
}

function skipString(code: string, start: number): number {
  const q = code[start];
  const n = code.length;
  let i = start;
  if (q === "'" || q === '"') {
    i++;
    while (i < n && code[i] !== q) i += code[i] === '\\' ? 2 : 1;
    return Math.min(n, i + 1);
  }
  if (q === '`') {
    i++;
    while (i < n) {
      if (code[i] === '\\') {
        i += 2;
        continue;
      }
      if (code[i] === '`') return i + 1;
      if (code[i] === '$' && code[i + 1] === '{') {
        const end = findMatching(code, i + 1, '{', '}');
        i = end < 0 ? n : end + 1;
        continue;
      }
      i++;
    }
    return n;
  }
  return i + 1;
}

function findMatching(
  code: string,
  openIdx: number,
  openCh: string,
  closeCh: string,
): number {
  let depth = 0;
  let i = openIdx;
  while (i < code.length) {
    const c = code[i]!;
    if (c === "'" || c === '"' || c === '`') {
      i = skipString(code, i);
      continue;
    }
    if (c === openCh) depth++;
    else if (c === closeCh) {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  return -1;
}

function splitTopLevel(text: string, sep = ',', trackAngles = false): string[] {
  const parts: string[] = [];
  let start = 0;
  let p = 0;
  let b = 0;
  let c = 0;
  let a = 0;
  let i = 0;
  while (i < text.length) {
    const ch = text[i]!;
    if (ch === "'" || ch === '"' || ch === '`') {
      i = skipString(text, i);
      continue;
    }
    if (ch === '(') p++;
    else if (ch === ')' && p > 0) p--;
    else if (ch === '[') b++;
    else if (ch === ']' && b > 0) b--;
    else if (ch === '{') c++;
    else if (ch === '}' && c > 0) c--;
    else if (trackAngles && ch === '<') a++;
    else if (trackAngles && ch === '>' && a > 0 && text[i - 1] !== '=') a--;
    else if (
      ch === sep &&
      p === 0 &&
      b === 0 &&
      c === 0 &&
      a === 0 &&
      !(
        sep === '=' &&
        (text[i + 1] === '>' ||
          text[i + 1] === '=' ||
          '=!<>'.includes(text[i - 1] ?? ''))
      )
    ) {
      parts.push(text.slice(start, i));
      start = i + 1;
    }
    i++;
  }
  parts.push(text.slice(start));
  return parts;
}

function unquote(lit: string): string | null {
  const s = lit.trim();
  if (
    (s.startsWith("'") && s.endsWith("'")) ||
    (s.startsWith('"') && s.endsWith('"'))
  ) {
    return s
      .slice(1, -1)
      .replace(/\\n/g, '\n')
      .replace(/\\t/g, '\t')
      .replace(/\\(['"\\])/g, '$1');
  }
  return null;
}

function parseObjectEntries(objInner: string): ObjectEntry[] {
  const entries: ObjectEntry[] = [];
  for (const raw of splitTopLevel(objInner, ',')) {
    const item = raw.trim();
    if (!item) continue;
    if (item.startsWith('...')) {
      entries.push({spread: item.slice(3).trim()});
      continue;
    }
    let p = 0;
    let b = 0;
    let c = 0;
    let colon = -1;
    for (let i = 0; i < item.length; i++) {
      const ch = item[i]!;
      if (ch === "'" || ch === '"' || ch === '`') {
        i = skipString(item, i) - 1;
        continue;
      }
      if (ch === '(') p++;
      else if (ch === ')' && p > 0) p--;
      else if (ch === '[') b++;
      else if (ch === ']' && b > 0) b--;
      else if (ch === '{') c++;
      else if (ch === '}' && c > 0) c--;
      else if (ch === ':' && p === 0 && b === 0 && c === 0) {
        colon = i;
        break;
      }
    }
    if (colon > 0) {
      const rawKey = item.slice(0, colon).trim();
      const key = unquote(rawKey) ?? rawKey;
      const value = item.slice(colon + 1).trim();
      if (/^[A-Za-z0-9_$-]+$/.test(key)) entries.push({key, value});
    } else if (/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(item)) {
      entries.push({key: item, value: item});
    }
  }
  return entries;
}

function parseStringArrayExpr(
  expr: string,
  constArrays: ReadonlyMap<string, readonly string[]>,
  constObjKeys: ReadonlyMap<string, readonly string[]>,
): string[] | null {
  let s = expr.trim();
  const freeze = s.match(/^Object\.freeze\s*\(([\s\S]*)\)$/);
  if (freeze?.[1]) s = freeze[1].trim();
  s = s
    .replace(/\s+as\s+const\s*$/, '')
    .replace(/\s+as\s+readonly\s+[^\]]+$/, '')
    .trim();
  if (/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(s)) {
    const known = constArrays.get(s);
    return known ? [...known] : null;
  }
  if (!s.startsWith('[')) return null;
  const close = findMatching(s, 0, '[', ']');
  if (close < 0) return null;
  const out: string[] = [];
  for (const part of splitTopLevel(s.slice(1, close), ',')) {
    const t = part.trim();
    if (!t) continue;
    const uq = unquote(t);
    if (uq !== null) {
      out.push(uq);
      continue;
    }
    const spreadKeys = t.match(
      /^\.\.\.Object\.keys\(\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*\)$/,
    );
    if (spreadKeys?.[1] && constObjKeys.has(spreadKeys[1])) {
      out.push(...constObjKeys.get(spreadKeys[1])!);
      continue;
    }
    const spreadArr = t.match(/^\.\.\.([A-Za-z_$][A-Za-z0-9_$]*)$/);
    if (spreadArr?.[1] && constArrays.has(spreadArr[1])) {
      out.push(...constArrays.get(spreadArr[1])!);
      continue;
    }
    return null;
  }
  return out;
}

function extractLeadingDescription(rawSrc: string): string {
  const lines = rawSrc.split('\n');
  const collected: string[] = [];
  for (let i = 0; i < Math.min(lines.length, 16); i++) {
    const line = (lines[i] ?? '').trim();
    if (!line) {
      if (collected.length > 0) break;
      continue;
    }
    if (line.startsWith('//')) {
      const text = line.replace(/^\/\/+\s*/, '').trim();
      if (text && !text.startsWith('@')) collected.push(text);
      continue;
    }
    if (line.startsWith('/*')) {
      for (let j = i; j < Math.min(lines.length, 24); j++) {
        const raw = lines[j] ?? '';
        const l = raw
          .trim()
          .replace(/^\/\*\*?\s*/, '')
          .replace(/\*\/\s*$/, '')
          .replace(/^\*\s?/, '')
          .trim();
        if (l && !l.startsWith('@')) collected.push(l);
        if (raw.includes('*/')) break;
      }
      break;
    }
    break;
  }
  const first = collected[0];
  if (!first) return '';
  let summary = normalizeWs(first)
    .replace(/\s*\(clients\/web\/SPEC\.md[^)]*\)\.?\s*$/, '')
    .trim();
  if (summary && !summary.endsWith('.')) summary += '.';
  return summary;
}

function collectModuleConstants(code: string): ModuleConstants {
  const constStrings = new Map<string, string>();
  const constArrays = new Map<string, readonly string[]>();
  const constObjKeys = new Map<string, readonly string[]>();
  const constObjects = new Map<string, ReadonlyMap<string, string>>();

  // Walk single- and comma-separated `const A = ..., B = [...]` declarations at depth 0.
  const recordBinding = (name: string, initStart: number): number => {
    let i = initStart;
    while (i < code.length && /\s/.test(code[i]!)) i++;
    const c = code[i];
    if (c === "'" || c === '"') {
      const endS = skipString(code, i);
      const val = unquote(code.slice(i, endS));
      if (val !== null) constStrings.set(name, val);
      return endS;
    }
    let target = i;
    let freezeOpen = -1;
    if (code.slice(i, i + 13) === 'Object.freeze') {
      const openP = code.indexOf('(', i + 13);
      if (openP > 0) {
        freezeOpen = openP;
        target = openP + 1;
        while (target < code.length && /\s/.test(code[target]!)) target++;
      }
    }
    let afterExpr = i;
    if (code[target] === '[') {
      const close = findMatching(code, target, '[', ']');
      if (close > target) {
        const arr = parseStringArrayExpr(
          code.slice(target, close + 1),
          constArrays,
          constObjKeys,
        );
        if (arr) constArrays.set(name, arr);
        afterExpr = close + 1;
      }
    } else if (code.slice(target, target + 18) === 'Object.fromEntries') {
      const openP = code.indexOf('(', target + 18);
      const closeP = openP > 0 ? findMatching(code, openP, '(', ')') : -1;
      if (closeP > openP) {
        const inner = code.slice(openP + 1, closeP).trim();
        const sm = inner.match(
          /^([A-Za-z_$][A-Za-z0-9_$]*)(?:\.slice\(\s*(\d+)(?:\s*,\s*(\d+))?\s*\))?\.map\(/,
        );
        if (sm?.[1] && constArrays.has(sm[1])) {
          const base = constArrays.get(sm[1])!;
          const lo = sm[2] !== undefined ? Number(sm[2]) : 0;
          const hi = sm[3] !== undefined ? Number(sm[3]) : base.length;
          constObjKeys.set(name, base.slice(lo, hi).map(propToAttr));
        }
        afterExpr = closeP + 1;
      }
    } else if (code[target] === '{') {
      const close = findMatching(code, target, '{', '}');
      if (close > target) {
        const entries = parseObjectEntries(code.slice(target + 1, close));
        const keys = entries.flatMap((e) => (e.key ? [propToAttr(e.key)] : []));
        if (keys.length > 0) constObjKeys.set(name, keys);
        const map = new Map<string, string>();
        for (const e of entries) {
          if (e.spread && constObjects.has(e.spread)) {
            for (const [sk, sv] of constObjects.get(e.spread)!) map.set(sk, sv);
          } else if (e.key && e.value !== undefined) {
            map.set(e.key, e.value);
          }
        }
        constObjects.set(name, map);
        afterExpr = close + 1;
      }
    }
    if (freezeOpen > 0) {
      const closeF = findMatching(code, freezeOpen, '(', ')');
      if (closeF >= afterExpr) afterExpr = closeF + 1;
    }
    // Advance across remaining initializer tokens at depth 0 to the next `,` or `;`.
    let p = 0;
    let b = 0;
    let br = 0;
    let k = afterExpr;
    while (k < code.length) {
      const ch = code[k]!;
      if (ch === "'" || ch === '"' || ch === '`') {
        k = skipString(code, k);
        continue;
      }
      if (ch === '(') p++;
      else if (ch === ')' && p > 0) p--;
      else if (ch === '[') b++;
      else if (ch === ']' && b > 0) b--;
      else if (ch === '{') br++;
      else if (ch === '}') {
        if (br === 0) break;
        br--;
      } else if (p === 0 && b === 0 && br === 0 && (ch === ',' || ch === ';')) {
        break;
      }
      k++;
    }
    return k;
  };

  for (const m of code.matchAll(
    /\b(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)(?:\s*:[^=;,]+?)?\s*=\s*/g,
  )) {
    let pos = recordBinding(m[1]!, m.index + m[0].length);
    while (pos < code.length && code[pos] === ',') {
      const next = code
        .slice(pos + 1)
        .match(/^\s*([A-Za-z_$][A-Za-z0-9_$]*)(?:\s*:[^=;,]+?)?\s*=\s*/);
      if (!next?.[1]) break;
      pos = recordBinding(next[1], pos + 1 + next[0].length);
    }
  }
  return {constStrings, constArrays, constObjKeys, constObjects};
}

function collectModuleExports(code: string): string[] {
  const names = new Set<string>();
  for (const m of code.matchAll(
    /\bexport\s+(?:abstract\s+)?(?:class|function)\s+([A-Za-z_$][A-Za-z0-9_$]*)/g,
  )) {
    names.add(m[1]!);
  }
  for (const m of code.matchAll(
    /\bexport\s+(?:const|let)\s+([A-Za-z_$][A-Za-z0-9_$]*)/g,
  )) {
    names.add(m[1]!);
  }
  for (const m of code.matchAll(/\bexport\s*\{([^}]+)\}(?!\s*from\b)/g)) {
    for (const part of m[1]!.split(',')) {
      const t = part.trim();
      if (!t || t.startsWith('type ')) continue;
      const asMatch = t.match(/\bas\s+([A-Za-z_$][A-Za-z0-9_$]*)$/);
      const ident = asMatch?.[1] ?? t;
      if (/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(ident)) names.add(ident);
    }
  }
  return [...names].sort(asciiCmp);
}

function findComponentRegistration(
  code: string,
  stem: string,
  constStrings: ReadonlyMap<string, string>,
): {readonly tagName: string; readonly className: string | null} {
  const fallbackTag = `imp-${stem.replace(/_/g, '-')}`;
  const regs: Array<{readonly tagName: string; readonly className: string}> =
    [];
  for (const m of code.matchAll(
    /\b(?:defineComponent|customElements\.define)\s*\(\s*([^,)]+?)\s*,\s*([A-Za-z_$][A-Za-z0-9_$]*)/g,
  )) {
    const rawTag = m[1]!.trim();
    const className = m[2]!.trim();
    const tagName = unquote(rawTag) ?? constStrings.get(rawTag) ?? null;
    if (tagName?.startsWith('imp-')) regs.push({tagName, className});
  }
  if (regs.length > 0)
    return regs.find((r) => r.tagName === fallbackTag) ?? regs[0]!;
  return {tagName: fallbackTag, className: null};
}

function findClassBlock(
  code: string,
  preferredName: string | null,
): {
  readonly name: string;
  readonly baseName: string;
  readonly body: string;
} | null {
  const candidates: Array<{
    readonly name: string;
    readonly baseName: string;
    readonly body: string;
  }> = [];
  for (const m of code.matchAll(
    /\bexport\s+(?:abstract\s+)?class\s+([A-Za-z_$][A-Za-z0-9_$]*)\b/g,
  )) {
    const name = m[1]!;
    let i = m.index + m[0].length;
    while (i < code.length && /\s/.test(code[i]!)) i++;
    if (code[i] === '<') {
      const ca = findMatching(code, i, '<', '>');
      if (ca > i) i = ca + 1;
    }
    const ext = code.slice(i).match(/^\s*extends\s+([A-Za-z0-9_$.]+)/);
    if (!ext?.[1]) continue;
    let braceIdx = i + ext[0].length;
    while (braceIdx < code.length && code[braceIdx] !== '{') {
      if (code[braceIdx] === '<') {
        const ca = findMatching(code, braceIdx, '<', '>');
        if (ca > braceIdx) {
          braceIdx = ca + 1;
          continue;
        }
      }
      braceIdx++;
    }
    const closeBrace = findMatching(code, braceIdx, '{', '}');
    if (closeBrace > braceIdx) {
      candidates.push({
        name,
        baseName: ext[1],
        body: code.slice(braceIdx + 1, closeBrace),
      });
    }
  }
  if (preferredName) {
    const exact = candidates.find((c) => c.name === preferredName);
    if (exact) return exact;
  }
  return candidates[0] ?? null;
}

function parseImpElementProps(
  classBody: string,
  constArrays: ReadonlyMap<string, readonly string[]>,
  constObjKeys: ReadonlyMap<string, readonly string[]>,
): PropSpecInfo[] {
  const pm = classBody.match(
    /\bstatic\s+(?:override\s+)?(?:readonly\s+)?props\b[^=]*=\s*/,
  );
  if (!pm || pm.index === undefined) return [];
  let i = pm.index + pm[0].length;
  while (i < classBody.length && /\s/.test(classBody[i]!)) i++;
  if (classBody.slice(i, i + 13) === 'Object.freeze') {
    const openP = classBody.indexOf('(', i + 13);
    if (openP > 0) {
      i = openP + 1;
      while (i < classBody.length && /\s/.test(classBody[i]!)) i++;
    }
  }
  if (classBody[i] !== '{') return [];
  const close = findMatching(classBody, i, '{', '}');
  if (close < 0) return [];
  const out: PropSpecInfo[] = [];
  for (const entry of parseObjectEntries(classBody.slice(i + 1, close))) {
    if (!entry.key || !entry.value?.startsWith('{')) continue;
    const endSpec = findMatching(entry.value, 0, '{', '}');
    if (endSpec < 0) continue;
    const specMap = new Map<string, string>();
    for (const se of parseObjectEntries(entry.value.slice(1, endSpec))) {
      if (se.key && se.value !== undefined) specMap.set(se.key, se.value);
    }
    const kind = unquote(specMap.get('kind') ?? '') ?? 'string';
    const valuesExpr = specMap.get('values');
    const values = valuesExpr
      ? parseStringArrayExpr(valuesExpr, constArrays, constObjKeys)
      : null;
    const typeText =
      kind === 'string' && values && values.length > 0
        ? values.map((v) => `'${v}'`).join(' | ')
        : kind;
    const rawDefault = specMap.get('default');
    const defaultText =
      rawDefault !== undefined
        ? normalizeWs(rawDefault)
        : kind === 'boolean'
          ? 'false'
          : undefined;
    const reflects = normalizeWs(specMap.get('reflect') ?? 'true') !== 'false';
    out.push({
      prop: entry.key,
      attr: propToAttr(entry.key),
      typeText,
      defaultText,
      reflects,
    });
  }
  return out;
}

function parseObservedAttributes(
  classBody: string,
  constArrays: ReadonlyMap<string, readonly string[]>,
  constObjKeys: ReadonlyMap<string, readonly string[]>,
): string[] {
  const fm = classBody.match(
    /\bstatic\s+(?:override\s+)?(?:readonly\s+)?observedAttributes\b[^=]*=\s*/,
  );
  if (fm && fm.index !== undefined) {
    let i = fm.index + fm[0].length;
    while (i < classBody.length && /\s/.test(classBody[i]!)) i++;
    if (classBody.slice(i, i + 13) === 'Object.freeze') {
      const openP = classBody.indexOf('(', i + 13);
      if (openP > 0) {
        i = openP + 1;
        while (i < classBody.length && /\s/.test(classBody[i]!)) i++;
      }
    }
    if (classBody[i] === '[') {
      const close = findMatching(classBody, i, '[', ']');
      if (close > i) {
        const parsed = parseStringArrayExpr(
          classBody.slice(i, close + 1),
          constArrays,
          constObjKeys,
        );
        if (parsed) return parsed;
      }
    } else {
      const ident = classBody.slice(i).match(/^([A-Za-z_$][A-Za-z0-9_$]*)/);
      if (ident?.[1] && constArrays.has(ident[1]))
        return [...constArrays.get(ident[1])!];
    }
  }
  const gm = classBody.match(
    /\bstatic\s+(?:override\s+)?get\s+observedAttributes\s*\(\s*\)[^{]*\{/,
  );
  if (gm && gm.index !== undefined) {
    const braceIdx = gm.index + gm[0].length - 1;
    const close = findMatching(classBody, braceIdx, '{', '}');
    if (close > braceIdx) {
      const ret = classBody
        .slice(braceIdx + 1, close)
        .match(/\breturn\s+([\s\S]+?)\s*;?\s*$/);
      if (ret?.[1]) {
        const parsed = parseStringArrayExpr(ret[1], constArrays, constObjKeys);
        if (parsed) return parsed;
      }
    }
  }
  return [];
}

function splitClassMembers(
  body: string,
): Array<{readonly header: string; readonly hasBody: boolean}> {
  const members: Array<{readonly header: string; readonly hasBody: boolean}> =
    [];
  const n = body.length;
  let i = 0;
  while (i < n) {
    while (i < n && /[\s;]/.test(body[i]!)) i++;
    if (i >= n) break;
    const start = i;
    let p = 0;
    let b = 0;
    let a = 0;
    let sawAssign = false;
    while (i < n) {
      const ch = body[i]!;
      if (ch === "'" || ch === '"' || ch === '`') {
        i = skipString(body, i);
        continue;
      }
      if (ch === '(') p++;
      else if (ch === ')' && p > 0) p--;
      else if (ch === '[') b++;
      else if (ch === ']' && b > 0) b--;
      else if (ch === '<' && !sawAssign && p === 0 && b === 0) a++;
      else if (ch === '>' && a > 0 && body[i - 1] !== '=') a--;
      else if (
        ch === '=' &&
        p === 0 &&
        b === 0 &&
        a === 0 &&
        body[i + 1] !== '>'
      )
        sawAssign = true;
      else if (ch === '{' && p === 0 && b === 0 && a === 0) {
        const close = findMatching(body, i, '{', '}');
        if (close < 0) {
          i = n;
          break;
        }
        if (!sawAssign) {
          members.push({header: body.slice(start, i).trim(), hasBody: true});
          i = close + 1;
          break;
        }
        i = close + 1;
        continue;
      } else if (ch === ';' && p === 0 && b === 0 && a === 0) {
        members.push({header: body.slice(start, i).trim(), hasBody: false});
        i++;
        break;
      }
      i++;
    }
  }
  return members;
}

function parseParameters(paramsSrc: string): CemParameter[] {
  const out: CemParameter[] = [];
  for (const raw of splitTopLevel(paramsSrc, ',', true)) {
    const t = raw.trim();
    if (!t || t.startsWith('this:') || t === 'this') continue;
    const eqParts = splitTopLevel(t, '=', true);
    const lhs = (eqParts[0] ?? '').trim();
    const defVal =
      eqParts.length > 1 ? normalizeWs(eqParts.slice(1).join('=')) : undefined;
    const colonParts = splitTopLevel(lhs, ':', true);
    let name = (colonParts[0] ?? '').trim();
    const typeText =
      colonParts.length > 1
        ? cleanTypeText(colonParts.slice(1).join(':'))
        : undefined;
    let rest = false;
    let optional = false;
    if (name.startsWith('...')) {
      rest = true;
      name = name.slice(3).trim();
    }
    if (name.endsWith('?')) {
      optional = true;
      name = name.slice(0, -1).trim();
    }
    if (!/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(name)) continue;
    out.push({
      name,
      ...(typeText ? {type: {text: typeText}} : {}),
      ...(defVal !== undefined
        ? {default: defVal, optional: true}
        : optional
          ? {optional: true}
          : {}),
      ...(rest ? {rest: true} : {}),
    });
  }
  return out;
}

function parsePublicClassMembers(classBody: string): {
  readonly fields: Map<string, CemFieldMember>;
  readonly methods: Map<string, CemMethodMember>;
} {
  const getters = new Map<string, string | undefined>();
  const setters = new Map<string, string | undefined>();
  const fields = new Map<string, CemFieldMember>();
  const methods = new Map<string, CemMethodMember>();

  for (const m of splitClassMembers(classBody)) {
    let h = m.header;
    if (!h) continue;
    let isPrivate = false;
    let isStatic = false;
    let isReadonly = false;
    let isAsync = false;
    let isDeclare = false;
    for (;;) {
      const mod = h.match(
        /^(public|private|protected|static|override|readonly|abstract|async|declare)\s+/,
      );
      if (!mod?.[1]) break;
      const kw = mod[1];
      if (kw === 'private' || kw === 'protected') isPrivate = true;
      else if (kw === 'static') isStatic = true;
      else if (kw === 'readonly') isReadonly = true;
      else if (kw === 'async') isAsync = true;
      else if (kw === 'declare') isDeclare = true;
      h = h.slice(mod[0].length);
    }
    if (
      isPrivate ||
      isStatic ||
      h.startsWith('#') ||
      h.startsWith('_') ||
      h.startsWith('[')
    )
      continue;

    if (m.hasBody) {
      const acc = h.match(/^(get|set)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*\(/);
      if (acc?.[1] && acc[2]) {
        const name = acc[2];
        if (name.startsWith('_')) continue;
        const openP = h.indexOf('(');
        const closeP = findMatching(h, openP, '(', ')');
        if (closeP < 0) continue;
        if (acc[1] === 'get') {
          const ret = h.slice(closeP + 1).trim();
          getters.set(
            name,
            ret.startsWith(':') ? cleanTypeText(ret.slice(1)) : undefined,
          );
        } else {
          const params = parseParameters(h.slice(openP + 1, closeP));
          setters.set(name, params[0]?.type?.text);
        }
        continue;
      }
      const meth = h.match(/^([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:<|\()/);
      if (meth?.[1]) {
        const name = meth[1];
        if (name.startsWith('_') || LIFECYCLE_METHODS.has(name)) continue;
        let idx = name.length;
        while (idx < h.length && /\s/.test(h[idx]!)) idx++;
        if (h[idx] === '<') {
          const ca = findMatching(h, idx, '<', '>');
          if (ca < 0) continue;
          idx = ca + 1;
          while (idx < h.length && /\s/.test(h[idx]!)) idx++;
        }
        if (h[idx] !== '(') continue;
        const closeP = findMatching(h, idx, '(', ')');
        if (closeP < 0) continue;
        const params = parseParameters(h.slice(idx + 1, closeP));
        const retRaw = h.slice(closeP + 1).trim();
        const retType = retRaw.startsWith(':')
          ? cleanTypeText(retRaw.slice(1))
          : isAsync
            ? 'Promise<unknown>'
            : undefined;
        methods.set(name, {
          kind: 'method',
          name,
          privacy: 'public',
          ...(params.length > 0 ? {parameters: params} : {}),
          ...(retType ? {return: {type: {text: retType}}} : {}),
        });
      }
    } else {
      const fm = h.match(/^([A-Za-z_$][A-Za-z0-9_$]*)(\??)\s*(?::|=|$)/);
      if (!fm?.[1] || fm[1].startsWith('_')) continue;
      const name = fm[1];
      const rest = h.slice(name.length + (fm[2]?.length ?? 0)).trim();
      let typeText: string | undefined;
      let defaultText: string | undefined;
      if (rest.startsWith(':')) {
        const eqParts = splitTopLevel(rest.slice(1), '=', true);
        typeText = cleanTypeText(eqParts[0] ?? '');
        if (eqParts.length > 1)
          defaultText = normalizeWs(eqParts.slice(1).join('='));
      } else if (rest.startsWith('=')) {
        defaultText = normalizeWs(rest.slice(1));
      }
      if (isDeclare && typeText?.startsWith('(')) {
        const closeP = findMatching(typeText, 0, '(', ')');
        const arrow =
          closeP > 0
            ? typeText.slice(closeP + 1).match(/^\s*=>\s*([\s\S]+)$/)
            : null;
        if (arrow?.[1]) {
          const params = parseParameters(typeText.slice(1, closeP));
          methods.set(name, {
            kind: 'method',
            name,
            privacy: 'public',
            ...(params.length > 0 ? {parameters: params} : {}),
            return: {type: {text: cleanTypeText(arrow[1])}},
          });
          continue;
        }
      }
      fields.set(name, {
        kind: 'field',
        name,
        privacy: 'public',
        ...(isReadonly ? {readonly: true} : {}),
        ...(typeText ? {type: {text: typeText}} : {}),
        ...(defaultText &&
        defaultText.length <= 64 &&
        !defaultText.includes('=>')
          ? {default: defaultText}
          : {}),
      });
    }
  }

  for (const [name, gType] of getters) {
    const hasSetter = setters.has(name);
    const typeText = gType ?? setters.get(name);
    fields.set(name, {
      kind: 'field',
      name,
      privacy: 'public',
      ...(!hasSetter ? {readonly: true} : {}),
      ...(typeText ? {type: {text: typeText}} : {}),
    });
  }
  for (const [name, sType] of setters) {
    if (getters.has(name)) continue;
    fields.set(name, {
      kind: 'field',
      name,
      privacy: 'public',
      ...(sType ? {type: {text: sType}} : {}),
    });
  }
  return {fields, methods};
}

function extractEvents(code: string): CemEvent[] {
  const byName = new Map<string, string>();
  const record = (
    name: string | undefined,
    detailType: string | null | undefined,
  ): void => {
    if (!name || !/^imp-[a-z][a-z0-9-]*$/.test(name)) return;
    const prev = byName.get(name);
    const next = detailType ? cleanTypeText(detailType) : null;
    if (!prev || (prev === 'CustomEvent' && next)) {
      byName.set(name, next ? `CustomEvent<${next}>` : 'CustomEvent');
    }
  };

  for (const m of code.matchAll(
    /\bnew\s+CustomEvent\s*(?:<((?:[^<>]|<[^<>]*>)+)>)?\s*\(\s*['"](imp-[a-z][a-z0-9-]*)['"]/g,
  )) {
    const dt = m[1]?.trim();
    record(m[2], dt && dt !== 'D' && dt !== 'T' ? dt : null);
  }
  for (const m of code.matchAll(
    /\b(?:this\._?(?:emit|fire)|_?(?:emit|fire))\s*(?:<((?:[^<>]|<[^<>]*>)+)>)?\s*\(\s*['"](imp-[a-z][a-z0-9-]*)['"]([^;\n]*)/g,
  )) {
    let detail: string | null = m[1]?.trim() || null;
    if (detail === 'D' || detail === 'T') detail = null;
    if (!detail)
      detail =
        m[3]?.match(/\bsatisfies\s+([A-Za-z_$][A-Za-z0-9_$]*)/)?.[1] ?? null;
    record(m[2], detail);
  }
  for (const m of code.matchAll(
    /\b(?:emitEvent|emitImp|dispatchImp)\s*(?:<((?:[^<>]|<[^<>]*>)+)>)?\s*\([^,]+,\s*['"](imp-[a-z][a-z0-9-]*)['"]/g,
  )) {
    record(m[2], m[1]);
  }
  for (const m of code.matchAll(
    /\bfor\s*\(\s*const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s+of\s+\[([^\]]+)\][^{;\n]*\)\s*(?:\{[^}]*?)?(?:[A-Za-z_$][A-Za-z0-9_$]*\.)?dispatchEvent\s*\(\s*new\s+CustomEvent\s*\(\s*\1\b/g,
  )) {
    for (const em of (m[2] ?? '').matchAll(/['"](imp-[a-z][a-z0-9-]*)['"]/g))
      record(em[1], null);
  }

  return [...byName.entries()]
    .sort(([a], [b]) => asciiCmp(a, b))
    .map(([name, text]) => ({name, type: {text}}));
}

function extractSlots(
  rawTs: string,
  code: string,
  rawCss: string,
  stem: string,
  constArrays: ReadonlyMap<string, readonly string[]>,
): CemSlot[] {
  const named = new Set<string>();
  // Ignore CSS comments and host self/ancestor-slot selectors (`:scope[data-slot="float"]`,
  // `:scope:not([data-slot='bottombar'], [data-slot='bottombar'] *)`) — only match child slot rules.
  const childCss = rawCss
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/:scope:not\([^)]*\)/g, ':scope')
    .replace(/:scope\[[^\]]*data-slot[^\]]*\]/g, ':scope');
  for (const src of [code, childCss]) {
    for (const m of src.matchAll(
      /data-slot\s*=\s*["']([a-z][a-z0-9-]*)["']/g,
    )) {
      if (m[1] && m[1] !== 'default') named.add(m[1]);
    }
  }
  for (const m of code.matchAll(
    /\bslotChildren\s*\([^,)]+,\s*['"]([a-z][a-z0-9-]*)['"]\s*\)/g,
  )) {
    if (m[1] && m[1] !== 'default') named.add(m[1]);
  }
  // Exclude `this.dataset['slot']` / `this.getAttribute('data-slot')` where an element inspects
  // its own slot placement inside a parent container (e.g. `<imp-pane data-slot="float">`).
  for (const m of code.matchAll(
    /(?<!\bthis\.)(?:getAttribute\(\s*['"]data-slot['"]\s*\)|dataset(?:\[['"]slot['"]\]|\.slot))\s*===\s*['"]([a-z][a-z0-9-]*)['"]/g,
  )) {
    if (m[1] && m[1] !== 'default') named.add(m[1]);
  }
  for (const m of rawTs.matchAll(/@slot\s+([a-z][a-z0-9-]*)\b/g)) {
    if (m[1] && m[1] !== 'default') named.add(m[1]);
  }
  for (const [k, arr] of constArrays) {
    if (
      /(?:^|_)SLOTS$/.test(k) &&
      arr.every((v) => /^[a-z][a-z0-9-]*$/.test(v))
    ) {
      for (const v of arr) if (v !== 'default') named.add(v);
    }
  }

  const hasDefault =
    DEFAULT_SLOT_COMPONENTS.has(stem) ||
    /\bslotChildren\s*\([^,)]+\)/.test(code) ||
    /\bslotChildren\s*\([^,)]+,\s*['"]default['"]\s*\)/.test(code) ||
    /data-slot\s*=\s*["']default["']/.test(code) ||
    /:scope\s*>\s*:not\(\[data-(?:part|slot)/.test(childCss) ||
    /:scope\s*>\s*\[data-view\b/.test(code) ||
    /@slot\s+(?:-|default\b)/.test(rawTs);

  const slots: CemSlot[] = [];
  if (hasDefault)
    slots.push({name: '', description: 'Default Light-DOM content.'});
  for (const s of [...named].sort(asciiCmp)) {
    slots.push({
      name: s,
      description: `Direct child with data-slot="${s}" (0-reparent).`,
    });
  }
  return slots;
}

function buildCommandFromMap(
  map: ReadonlyMap<string, string>,
  consts: ModuleConstants,
): CemDrivableCommand | null {
  const rawId = map.get('id');
  if (!rawId) return null;
  const id = unquote(rawId) ?? consts.constStrings.get(rawId) ?? null;
  if (!id || !/^[a-z][a-z0-9_.-]*$/.test(id)) return null;
  const door = unquote(map.get('door') ?? '') ?? undefined;
  const title = unquote(map.get('title') ?? '') ?? undefined;
  const description = unquote(map.get('description') ?? '') ?? undefined;
  const capExpr = map.get('capabilities');
  const caps = capExpr
    ? parseStringArrayExpr(capExpr, consts.constArrays, consts.constObjKeys)
    : null;
  return {
    id,
    ...(door ? {door} : {}),
    ...(caps && caps.length > 0 ? {capabilities: caps} : {}),
    ...(title ? {title} : {}),
    ...(description ? {description} : {}),
  };
}

function parseCommandObject(
  objInner: string,
  consts: ModuleConstants,
): CemDrivableCommand | null {
  const map = new Map<string, string>();
  for (const entry of parseObjectEntries(objInner)) {
    if (entry.spread && consts.constObjects.has(entry.spread)) {
      for (const [sk, sv] of consts.constObjects.get(entry.spread)!)
        map.set(sk, sv);
    } else if (entry.key && entry.value !== undefined) {
      map.set(entry.key, entry.value);
    }
  }
  return buildCommandFromMap(map, consts);
}

function extractDrivable(
  code: string,
  consts: ModuleConstants,
): CemDrivableInfo | null {
  if (
    !/\battachDrivable\s*\(/.test(code) &&
    !/\bdrivable\s*\(\s*\)\s*:\s*DrivableSpec\b/.test(code)
  ) {
    return null;
  }
  const byId = new Map<string, CemDrivableCommand>();
  let kind: string | undefined;

  const cmdHelperPrefix = new Map<string, string>();
  for (const m of code.matchAll(
    /\bconst\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*\(\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*string\b[\s\S]{0,260}?`([a-z][a-z0-9_]*\.)\$\{\2\}`/g,
  )) {
    if (m[1] && m[3]) cmdHelperPrefix.set(m[1], m[3]);
  }

  const specStarts: number[] = [];
  for (const m of code.matchAll(
    /\battachDrivable\s*(?:<[^>]+>)?\s*\([^,]+,\s*\{/g,
  )) {
    specStarts.push(m.index + m[0].length - 1);
  }
  for (const m of code.matchAll(
    /\bprotected\s+(?:override\s+)?drivable\s*\(\s*\)[^{]*\{/g,
  )) {
    const fnOpen = m.index + m[0].length - 1;
    const fnClose = findMatching(code, fnOpen, '{', '}');
    if (fnClose > fnOpen) {
      const ret = code.slice(fnOpen, fnClose + 1).match(/\breturn\s*\{/);
      if (ret && ret.index !== undefined)
        specStarts.push(fnOpen + ret.index + ret[0].length - 1);
    }
  }

  const parseCommandsArray = (arrSlice: string): void => {
    for (const rawItem of splitTopLevel(arrSlice, ',')) {
      let item = rawItem.trim();
      if (!item) continue;
      const cond = item.match(
        /^\.\.\.\([\s\S]*?\?\s*\[([\s\S]*)\]\s*:\s*\[\s*\]\s*\)$/,
      );
      if (cond?.[1]) {
        parseCommandsArray(cond[1]);
        continue;
      }
      if (item.startsWith('...')) item = item.slice(3).trim();
      if (item.startsWith('{')) {
        const endO = findMatching(item, 0, '{', '}');
        if (endO > 0) {
          const cmd = parseCommandObject(item.slice(1, endO), consts);
          if (cmd && !byId.has(cmd.id)) byId.set(cmd.id, cmd);
        }
      } else if (
        /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(item) &&
        consts.constObjects.has(item)
      ) {
        const cmd = buildCommandFromMap(consts.constObjects.get(item)!, consts);
        if (cmd && !byId.has(cmd.id)) byId.set(cmd.id, cmd);
      } else {
        const call = item.match(/^([A-Za-z_$][A-Za-z0-9_$]*)\s*\(/);
        if (!call?.[1]) continue;
        const openP = item.indexOf('(');
        const closeP = findMatching(item, openP, '(', ')');
        if (closeP <= openP) continue;
        const args = splitTopLevel(item.slice(openP + 1, closeP), ',').map(
          (a) => a.trim(),
        );
        const first = args[0] ? unquote(args[0]) : null;
        if (!first) continue;
        const prefix = cmdHelperPrefix.get(call[1]) ?? '';
        const id = first.includes('.')
          ? first
          : prefix
            ? `${prefix}${first}`
            : null;
        if (!id || !/^[a-z][a-z0-9_.-]*$/.test(id) || byId.has(id)) continue;
        const litArgs = args.slice(1).map((a) => unquote(a));
        const doorIdx = litArgs.findIndex(
          (v) => v === 'read' || v === 'two-way' || v === 'one-way',
        );
        let door: string | undefined;
        let title: string | undefined;
        let description: string | undefined;
        let capabilities: readonly string[] | undefined;
        if (doorIdx >= 0) {
          door = litArgs[doorIdx] ?? undefined;
          if (doorIdx >= 1 && litArgs[0]) title = litArgs[0];
          if (doorIdx >= 2 && litArgs[1]) description = litArgs[1];
          const cap = litArgs[doorIdx + 1];
          if (cap && /^[a-z]+\.[a-z0-9_.-]+$/.test(cap)) capabilities = [cap];
        } else if (prefix) {
          door = args[2] === 'true' ? 'read' : 'two-way';
        }
        byId.set(id, {
          id,
          ...(door ? {door} : {}),
          ...(capabilities ? {capabilities} : {}),
          ...(title ? {title} : {}),
          ...(description ? {description} : {}),
        });
      }
    }
  };

  for (const openIdx of specStarts) {
    const closeIdx = findMatching(code, openIdx, '{', '}');
    if (closeIdx < 0) continue;
    for (const entry of parseObjectEntries(code.slice(openIdx + 1, closeIdx))) {
      if (
        (entry.key === 'kind' || entry.key === 'role') &&
        !kind &&
        entry.value
      ) {
        const r = unquote(entry.value);
        if (r) kind = r;
      } else if (entry.key === 'commands' && entry.value) {
        const v = entry.value.trim();
        if (v.startsWith('[')) {
          const endA = findMatching(v, 0, '[', ']');
          if (endA > 0) parseCommandsArray(v.slice(1, endA));
        } else if (/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(v)) {
          const am = code.match(
            new RegExp(`\\b(?:const|let)\\s+${v}\\b[^=]*=\\s*\\[`),
          );
          if (am && am.index !== undefined) {
            const aOpen = am.index + am[0].length - 1;
            const aClose = findMatching(code, aOpen, '[', ']');
            if (aClose > aOpen)
              parseCommandsArray(code.slice(aOpen + 1, aClose));
          }
          for (const pm of code.matchAll(
            new RegExp(`\\b${v}\\.push\\s*\\(\\s*\\{`, 'g'),
          )) {
            const pOpen = pm.index + pm[0].length - 1;
            const pClose = findMatching(code, pOpen, '{', '}');
            if (pClose > pOpen) {
              const cmd = parseCommandObject(
                code.slice(pOpen + 1, pClose),
                consts,
              );
              if (cmd && !byId.has(cmd.id)) byId.set(cmd.id, cmd);
            }
          }
        }
      }
    }
  }

  for (const m of code.matchAll(
    /\{\s*(?:\.\.\.[A-Za-z_$][A-Za-z0-9_$]*\s*,\s*)?id\s*:\s*['"]([a-z][a-z0-9_]*\.[a-z][a-z0-9_.-]*)['"]/g,
  )) {
    const id = m[1]!;
    const oClose = findMatching(code, m.index, '{', '}');
    if (oClose > m.index && !byId.has(id)) {
      const slice = code.slice(m.index + 1, oClose);
      if (/\b(?:run|execute)\s*[:(]/.test(slice)) {
        const cmd = parseCommandObject(slice, consts);
        if (cmd) byId.set(cmd.id, cmd);
      }
    }
  }

  return {
    registered: true,
    ...(kind ? {kind} : {}),
    commands: [...byId.values()].sort((a, b) => asciiCmp(a.id, b.id)),
  };
}

function analyzeCss(rawCss: string): {
  readonly cssLayer: string | null;
  readonly cssScope: string | null;
  readonly cssParts: readonly {readonly name: string}[];
} {
  const css = rawCss.replace(/\/\*[\s\S]*?\*\//g, ' ');
  const cssLayer = css.match(/@layer\s+([a-z][a-z0-9_-]*)\s*\{/)?.[1] ?? null;
  const scopes: string[] = [];
  for (const m of css.matchAll(/@scope\s*(\([^)]+\)(?:\s+to\s+\([^)]+\))?)/g)) {
    if (!m[1]) continue;
    const sc = `@scope ${normalizeWs(m[1])}`;
    if (!scopes.includes(sc)) scopes.push(sc);
  }
  const parts = new Set<string>();
  for (const m of css.matchAll(
    /data-part(?:\^|\$|\*)?=\s*["']([a-z][a-z0-9_-]*)["']/g,
  )) {
    if (m[1]) parts.add(m[1]);
  }
  return {
    cssLayer,
    cssScope: scopes.join('; ') || null,
    cssParts: [...parts].sort(asciiCmp).map((name) => ({name})),
  };
}

function analyzeComponent(uiDir: string, stem: string): AnalyzedComponent {
  const rawTs = readFileSync(join(uiDir, 'components', `${stem}.ts`), 'utf8');
  const rawCss = readFileSync(join(uiDir, 'components', `${stem}.css`), 'utf8');
  const code = stripComments(rawTs);
  const cssInfo = analyzeCss(rawCss);
  const modulePath = `ui/components/${stem}.js`;
  const cssRelPath = `ui/components/${stem}.css`;
  const fixtureRelPath = existsSync(
    join(uiDir, 'gallery', 'fixtures', `${stem}.fixture.ts`),
  )
    ? `clients/web/gallery/fixtures/${stem}.fixture.ts`
    : undefined;

  const consts = collectModuleConstants(code);
  const reg = findComponentRegistration(code, stem, consts.constStrings);
  const cls = findClassBlock(code, reg.className);
  if (!cls)
    throw new Error(
      `clients/web/components/${stem}.ts: no exported custom-element class found`,
    );

  const description = extractLeadingDescription(rawTs);
  const propSpecs = parseImpElementProps(
    cls.body,
    consts.constArrays,
    consts.constObjKeys,
  );
  const explicitAttrs = parseObservedAttributes(
    cls.body,
    consts.constArrays,
    consts.constObjKeys,
  );
  const {fields, methods} = parsePublicClassMembers(cls.body);

  const attrOrder: string[] = [];
  const attrByName = new Map<string, CemAttribute>();
  for (const ps of propSpecs) {
    if (!attrByName.has(ps.attr)) {
      attrOrder.push(ps.attr);
      attrByName.set(ps.attr, {
        name: ps.attr,
        type: {text: ps.typeText},
        fieldName: ps.prop,
        ...(ps.defaultText !== undefined ? {default: ps.defaultText} : {}),
      });
    }
    const existing = fields.get(ps.prop);
    fields.set(ps.prop, {
      kind: 'field',
      name: ps.prop,
      privacy: 'public',
      type: existing?.type ?? {text: ps.typeText},
      attribute: ps.attr,
      reflects: ps.reflects,
      ...(ps.defaultText !== undefined ? {default: ps.defaultText} : {}),
      ...(existing?.readonly ? {readonly: true} : {}),
    });
  }

  for (const attrName of explicitAttrs) {
    if (attrByName.has(attrName)) continue;
    attrOrder.push(attrName);
    const propName = attrToProp(attrName);
    const linked = fields.get(propName);
    if (linked) {
      attrByName.set(attrName, {
        name: attrName,
        ...(linked.type ? {type: {text: linked.type.text}} : {}),
        ...(linked.default !== undefined ? {default: linked.default} : {}),
        fieldName: propName,
      });
      if (!linked.attribute)
        fields.set(propName, {...linked, attribute: attrName});
    } else {
      attrByName.set(attrName, {name: attrName, type: {text: 'string'}});
    }
  }

  const attributes = attrOrder.map((n) => attrByName.get(n)!);
  const sortedFields = [...fields.values()].sort((a, b) =>
    asciiCmp(a.name, b.name),
  );
  const sortedMethods = [...methods.values()].sort((a, b) =>
    asciiCmp(a.name, b.name),
  );
  const members: CemMember[] = [...sortedFields, ...sortedMethods];
  const events = extractEvents(code);
  const slots = extractSlots(rawTs, code, rawCss, stem, consts.constArrays);
  const drivable: CemDrivableInfo = extractDrivable(code, consts) ?? {
    registered: false,
    commands: [],
  };

  const superclass =
    cls.baseName === 'ImpElement'
      ? {name: 'ImpElement', module: 'ui/components/element.js'}
      : {name: 'HTMLElement'};

  const custom: CemCustomMetadata = {
    stylesheet: cssRelPath,
    cssLayer: cssInfo.cssLayer,
    cssScope: cssInfo.cssScope,
    drivable,
    ...(fixtureRelPath ? {fixture: fixtureRelPath} : {}),
  };

  const decl: CemDeclaration = {
    kind: 'class',
    description,
    name: cls.name,
    superclass,
    tagName: reg.tagName,
    customElement: true,
    ...(attributes.length > 0 ? {attributes} : {}),
    ...(members.length > 0 ? {members} : {}),
    ...(events.length > 0 ? {events} : {}),
    ...(slots.length > 0 ? {slots} : {}),
    ...(cssInfo.cssParts.length > 0 ? {cssParts: cssInfo.cssParts} : {}),
    custom,
  };

  const exportsList: CemExport[] = [
    ...collectModuleExports(code).map<CemExport>((name) => ({
      kind: 'js',
      name,
      declaration: {name, module: modulePath},
    })),
    {
      kind: 'custom-element-definition',
      name: reg.tagName,
      declaration: {name: cls.name, module: modulePath},
    },
  ];

  return {
    stem,
    tagName: reg.tagName,
    className: cls.name,
    modulePath,
    cssRelPath,
    description,
    attributes,
    fields: sortedFields,
    methods: sortedMethods,
    events,
    slots,
    drivable,
    cemModule: {
      kind: 'javascript-module',
      path: modulePath,
      declarations: [decl],
      exports: exportsList,
    },
  };
}

export function discoverV2ComponentStems(uiDir: string): string[] {
  const compDir = join(uiDir, 'components');
  if (!existsSync(compDir)) return [];
  const cssStems = readdirSync(compDir, {withFileTypes: true})
    .filter(
      (e) => (e.isFile() || e.isSymbolicLink()) && e.name.endsWith('.css'),
    )
    .map((e) => e.name.slice(0, -4))
    .sort(asciiCmp);
  for (const stem of cssStems) {
    if (!existsSync(join(compDir, `${stem}.ts`))) {
      throw new Error(
        `clients/web/components/${stem}.css is missing paired clients/web/components/${stem}.ts`,
      );
    }
  }
  return cssStems;
}

function extractThemeSummary(uiDir: string): ThemeSummary {
  const code = stripComments(
    readFileSync(join(uiDir, 'theme', 'theme.ts'), 'utf8'),
  );
  const tokens =
    collectModuleConstants(code).constArrays.get('THEME_TOKEN_NAMES') ?? [];
  if (tokens.length === 0)
    throw new Error('clients/web/theme/theme.ts: failed to extract THEME_TOKEN_NAMES');
  const themesDir = join(uiDir, 'theme', 'themes');
  const builtinThemes = existsSync(themesDir)
    ? readdirSync(themesDir, {withFileTypes: true})
        .filter((e) => e.isFile() && e.name.endsWith('.css'))
        .map((e) => e.name.slice(0, -4))
        .sort(asciiCmp)
    : [];
  return {tokens, builtinThemes};
}

function extractCoreModules(uiDir: string): CoreModuleSummary[] {
  const coreDir = join(uiDir, 'core');
  if (!existsSync(coreDir)) return [];
  const out: CoreModuleSummary[] = [];
  const visit = (dir: string, prefix: string): void => {
    const entries = readdirSync(dir, {withFileTypes: true}).sort((a, b) =>
      asciiCmp(a.name, b.name),
    );
    for (const e of entries) {
      if (e.isDirectory()) {
        if (e.name === 'dist' || e.name === 'tests') continue;
        visit(join(dir, e.name), prefix ? `${prefix}/${e.name}` : e.name);
      } else if (
        e.isFile() &&
        e.name.endsWith('.ts') &&
        !e.name.endsWith('.d.ts')
      ) {
        const relTs = prefix ? `${prefix}/${e.name}` : e.name;
        const raw = readFileSync(join(dir, e.name), 'utf8');
        out.push({
          path: `ui/core/${relTs.slice(0, -3)}.js`,
          description: extractLeadingDescription(raw),
          exports: collectModuleExports(stripComments(raw)),
        });
      }
    }
  };
  visit(coreDir, '');
  return out.sort((a, b) => asciiCmp(a.path, b.path));
}

function groupThemeTokens(
  tokens: readonly string[],
): Array<readonly [string, readonly string[]]> {
  const groups: ReadonlyArray<readonly [string, (t: string) => boolean]> = [
    ['Surfaces', (t) => /^--imp-(?:bg|surface-|scrim)/.test(t)],
    ['Ink & Borders', (t) => /^--imp-(?:fg|border(?:-strong)?$)/.test(t)],
    ['Accent & Status', (t) => /^--imp-(?:accent|ok|warn|danger|info)/.test(t)],
    ['Data-Viz', (t) => /^--imp-chart-/.test(t)],
    ['Type, Shape, Depth & Motion', () => true],
  ];
  const assigned = new Set<string>();
  const out: Array<readonly [string, readonly string[]]> = [];
  for (const [label, pred] of groups) {
    const matched = tokens.filter((t) => !assigned.has(t) && pred(t));
    for (const t of matched) assigned.add(t);
    if (matched.length > 0) out.push([label, matched]);
  }
  return out;
}

function renderLlmsTxt(
  theme: ThemeSummary,
  coreModules: readonly CoreModuleSummary[],
  components: readonly AnalyzedComponent[],
): string {
  const lines: string[] = [
    '# Impromptu UI',
    `> Zero-dependency, domain-free ES2022 Light-DOM UI system (clients/web/): ${theme.tokens.length} OKLCH tokens (theme/), ${coreModules.length} headless core modules (core/), ${components.length} <imp-*> components (components/). Full CEM ${CEM_SCHEMA_VERSION}: /custom-elements.json`,
    '',
    '## Authoring Rules',
    '- DAG: `theme -> core -> components -> packages/<name>/ui/*` (0 cross-plugin imports, 0 3P deps, 0 Shadow DOM, 0 inline styles/raw colors/`!important`).',
    '- Cascade: `@layer reset, tokens, base, components, widgets;` using CSS logical properties (`dir="rtl"` ready) and 0-reparent `data-slot="<name>"` direct children.',
    '- State & Doors: reflect scalar/boolean attrs; pass objects/arrays via JS props; emit typed `imp-*` `CustomEvent`s (`bubbles: true, composed: true`); classify actions as `read | two-way | one-way` and expose WebMCP commands via `attachDrivable` (`expectEpoch` TOCTOU guard; `one-way` requires human `<imp-confirm-gate>`).',
    '',
    `## Theme Tokens (${theme.tokens.length} public semantic tokens; themes: ${theme.builtinThemes.join(', ')})`,
    '- User-owned axes (`theme/theme.ts`): `colorScheme` (`light|dark|system`), `data-contrast` (`normal|more`), `--imp-density` (`compact|default|comfortable`), `--imp-text-scale` (`0.85..2`), `data-motion` (`full|reduce`), `dir` (`ltr|rtl`), `forced-colors: active`.',
  ];
  for (const [label, list] of groupThemeTokens(theme.tokens)) {
    lines.push(`- ${label} (${list.length}): ${list.join(', ')}`);
  }
  lines.push(
    '',
    `## Core Primitives (${coreModules.length} modules in core/)`,
  );
  for (const mod of coreModules) {
    const ordered = [
      ...mod.exports.filter((e) => !/^[A-Z0-9_]+$/.test(e)),
      ...mod.exports.filter((e) => /^[A-Z0-9_]+$/.test(e)),
    ];
    const shown = ordered.slice(0, 2).join(', ');
    const more = ordered.length > 2 ? ` (+${ordered.length - 2})` : '';
    lines.push(`- \`${mod.path}\`: ${shown}${more}`);
  }
  lines.push(
    '',
    `## Components (${components.length} Light-DOM custom elements; paired .js + .css; full types in /custom-elements.json)`,
  );
  for (const c of components) {
    const segs = [`- \`<${c.tagName}>\` (\`${c.modulePath}\`)`];
    const attrNames = c.attributes.map((a) => a.name);
    const linkedProps = new Set(
      c.attributes.flatMap((a) => (a.fieldName ? [a.fieldName] : [])),
    );
    const jsOnlyProps = c.fields
      .map((f) => f.name)
      .filter((n) => !linkedProps.has(n));
    if (attrNames.length > 0) segs.push(`attrs:${attrNames.join(',')}`);
    if (jsOnlyProps.length > 0) segs.push(`props:${jsOnlyProps.join(',')}`);
    if (c.events.length > 0)
      segs.push(`events:${c.events.map((e) => e.name).join(',')}`);
    if (c.slots.length > 0)
      segs.push(`slots:${c.slots.map((s) => s.name || 'default').join(',')}`);
    const cmds = c.drivable.commands.map((cmd) => cmd.id);
    if (cmds.length > 0) segs.push(`cmds:${cmds.join(',')}`);
    lines.push(segs.join('|'));
  }
  lines.push('');
  return lines.join('\n');
}

export function generateCemAndLlms(rootDir: string): GeneratedCemBundle {
  const uiDir = join(resolve(rootDir), 'clients', 'web');
  const stems = discoverV2ComponentStems(uiDir);
  if (stems.length === 0) {
    throw new Error(
      `No paired v2 components (clients/web/components/<name>.{ts,css}) found under ${uiDir}`,
    );
  }
  const components = stems.map((stem) => analyzeComponent(uiDir, stem));
  const theme = extractThemeSummary(uiDir);
  const coreModules = extractCoreModules(uiDir);
  const cem: CustomElementsManifest = {
    schemaVersion: CEM_SCHEMA_VERSION,
    readme: '',
    modules: components.map((c) => c.cemModule),
  };
  const cemJson = `${JSON.stringify(cem, null, 2)}\n`;
  const llmsTxt = renderLlmsTxt(theme, coreModules, components);
  const llmsBytes = Buffer.byteLength(llmsTxt, 'utf8');
  if (llmsBytes > LLMS_TXT_MAX_BYTES) {
    throw new Error(
      `clients/web/dist/llms.txt (${llmsBytes}B) exceeds ${LLMS_TXT_MAX_BYTES}B (16KiB) budget (clients/web/SPEC.md §1.2)`,
    );
  }
  return {
    cem,
    cemJson,
    llmsTxt,
    componentCount: components.length,
    tokenCount: theme.tokens.length,
    coreModuleCount: coreModules.length,
  };
}

function writeAtomic(filePath: string, content: string): void {
  mkdirSync(dirname(filePath), {recursive: true});
  const tmp = `${filePath}.${process.pid}.tmp`;
  try {
    writeFileSync(tmp, content, 'utf8');
    renameSync(tmp, filePath);
  } finally {
    if (existsSync(tmp)) {
      try {
        unlinkSync(tmp);
      } catch {
        /* ignore */
      }
    }
  }
}

function parseArgs(argv: readonly string[]): {
  readonly root: string;
  readonly check: boolean;
} {
  const here = dirname(fileURLToPath(import.meta.url));
  let root = resolve(here, '..', '..', '..');
  let check = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === '--check') check = true;
    else if (arg === '--root') {
      const next = argv[++i];
      if (!next) throw new Error('--root requires a directory argument');
      root = resolve(next);
    } else if (arg === '-h' || arg === '--help') {
      process.stdout.write(
        'Usage: clients/web/scripts/gen_cem.ts [--check] [--root <DIR>]\n' +
          'Generate or verify deterministic clients/web/dist/custom-elements.json (CEM 2.1.0) and clients/web/dist/llms.txt.\n',
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
  }
  return {root, check};
}

function main(): void {
  const {root, check} = parseArgs(process.argv.slice(2));
  const result = generateCemAndLlms(root);
  const distDir = join(root, 'clients', 'web', 'dist');
  const targets: ReadonlyArray<readonly [string, string, string]> = [
    [
      'clients/web/dist/custom-elements.json',
      join(distDir, 'custom-elements.json'),
      result.cemJson,
    ],
    ['clients/web/dist/llms.txt', join(distDir, 'llms.txt'), result.llmsTxt],
  ];
  if (check) {
    let drift = false;
    for (const [rel, abs, want] of targets) {
      if (!existsSync(abs) || readFileSync(abs, 'utf8') !== want) {
        process.stderr.write(
          `  ✗ CEM/llms.txt drift detected: ${rel} (run clients/web/scripts/gen_cem.ts or clients/web/scripts/build_frontend.sh)\n`,
        );
        drift = true;
      }
    }
    if (drift) process.exit(1);
    process.stdout.write(
      `  ✓ CEM ${CEM_SCHEMA_VERSION} + llms.txt check passed (${result.componentCount} components, ${result.tokenCount} tokens, ${result.coreModuleCount} core modules)\n`,
    );
    return;
  }
  for (const [, abs, want] of targets) {
    if (!existsSync(abs) || readFileSync(abs, 'utf8') !== want)
      writeAtomic(abs, want);
  }
  process.stdout.write(
    `  ✓ Generated clients/web/dist/custom-elements.json (CEM ${CEM_SCHEMA_VERSION}) + clients/web/dist/llms.txt (${result.componentCount} components, ${Buffer.byteLength(result.llmsTxt, 'utf8')}B llms.txt)\n`,
  );
}

function isDirectCliInvocation(entryArg: string | undefined): boolean {
  if (!entryArg || !existsSync(entryArg)) return false;
  try {
    return (
      realpathSync(entryArg) === realpathSync(fileURLToPath(import.meta.url))
    );
  } catch {
    return false;
  }
}

if (isDirectCliInvocation(process.argv[1])) {
  try {
    main();
  } catch (err: unknown) {
    process.stderr.write(
      `  ✗ gen_cem.ts: ${err instanceof Error ? err.message : String(err)}\n`,
    );
    process.exit(1);
  }
}
