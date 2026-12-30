#!/usr/bin/env node
// Deterministic zero-dependency ES2022 lexical identifier mangler for compiled
// `tsc` output (specs/instant-local-ui.md M1.3).
//
// Uses only Node.js built-ins and the already-resolved TypeScript compiler API
// (`--tsc <path>`, matching the `tsc` binary used by `build_frontend.sh`) so
// local and OSS CI builds produce byte-identical output with zero extra deps.
//
// Preserves:
//   - Exact public ESM export names (aliasing renamed `export const`/`function`
//     locals via a trailing `export{a as orig};`), mutable `export let`/`var`
//     and any imported binding in `pinnedImports` (keeping `esm_bundle.rs`
//     live `direct_ext_locals` intact), and class names (`constructor.name`).
//   - Property keys, private fields (`#x`), labels, `import.meta`, `new.target`.
//   - Shorthand object properties/destructuring (`{ foo }` -> `{ foo:a }`).
//   - Exact original whitespace/newlines/ASI/strings/regexes/comments (edits
//     are pure identifier-span splices; `tools/verify/_js_minify.py` runs next).
// Fails closed (returns input unchanged) on parse errors, `with`, direct
// `eval`, unicode-escaped identifiers, or unexpected AST identifier parents.
//
// Runtime: Node.js >= 22.18 (native erasable-TypeScript execution; 0 enum,
// namespace, or parameter properties).

import {existsSync, readFileSync, realpathSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {dirname, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

interface TsNode {
  readonly kind: number;
  readonly flags: number;
  readonly parent?: TsNode;
  readonly text?: string;
  readonly name?: TsNode;
  readonly propertyName?: TsNode;
  readonly questionDotToken?: TsNode;
  readonly dotDotDotToken?: TsNode;
  readonly initializer?: TsNode;
  readonly objectAssignmentInitializer?: TsNode;
  readonly expression?: TsNode;
  readonly body?: TsNode;
  readonly block?: TsNode;
  readonly statement?: TsNode;
  readonly thenStatement?: TsNode;
  readonly elseStatement?: TsNode;
  readonly statements?: readonly TsNode[];
  readonly parameters?: readonly TsNode[];
  readonly arguments?: readonly TsNode[];
  readonly operatorToken?: TsNode;
  readonly left?: TsNode;
  readonly tag?: TsNode;
  readonly condition?: TsNode;
  readonly whenTrue?: TsNode;
  readonly whenFalse?: TsNode;
  readonly operator?: number;
  readonly operand?: TsNode;
  readonly declarationList?: TsNode;
  readonly variableDeclaration?: TsNode;
  readonly moduleSpecifier?: TsNode;
  readonly modifiers?: readonly TsNode[];
  readonly declarations?: readonly TsNode[];
  readonly heritageClauses?: readonly TsNode[];
  readonly members?: readonly TsNode[];
  readonly label?: TsNode;
  getStart(sf: TsSourceFile): number;
  getEnd(): number;
  getText(sf: TsSourceFile): string;
}

interface TsSourceFile extends TsNode {
  readonly parseDiagnostics?: readonly unknown[];
}

/** Minimal subset of the TypeScript compiler API used for AST parsing and traversal. */
export interface TsApi {
  readonly SyntaxKind: Record<string, number>;
  readonly NodeFlags: Record<string, number>;
  readonly ScriptTarget: Record<string, number>;
  readonly ScriptKind: Record<string, number>;
  createSourceFile(
    fileName: string,
    sourceText: string,
    languageVersion: number,
    setParentNodes: boolean,
    scriptKind: number,
  ): TsSourceFile;
  forEachChild(node: TsNode, cb: (child: TsNode) => void): void;
}

type OccKind = 'plain' | 'shorthand' | 'import';

interface Occ {
  readonly start: number;
  readonly end: number;
  readonly kind: OccKind;
}

interface Binding {
  readonly name: string;
  readonly scope: Scope;
  readonly firstPos: number;
  readonly isVar: boolean;
  pinned: boolean;
  renamed: string | null;
  exportMod: { start: number; end: number } | null;
  isExportedFn: boolean;
  readonly occs: Occ[];
  readonly declScopes: Set<Scope>;
  readonly refScopes: Set<Scope>;
}

interface Scope {
  readonly parent: Scope | null;
  readonly isVarScope: boolean;
  readonly children: Scope[];
  readonly bindings: Map<string, Binding>;
  readonly forbidden: Set<string>;
  readonly declaredPinned: Set<string>;
}

interface PendingRef {
  readonly name: string;
  readonly start: number;
  readonly end: number;
  readonly kind: OccKind;
  readonly scope: Scope;
  readonly pinTarget: boolean;
}

const LOWER_CHARS = 'etnrisouaflchpdvmgybwkxjqz';
const UPPER_SYM_CHARS = 'ETNRISOUAFLCHPDVMGYBWKXJQZ_$';
const DIGIT_UPPER_SYM_CHARS = '0123456789ETNRISOUAFLCHPDVMGYBWKXJQZ_$';
const FIRST_CHARS = LOWER_CHARS + UPPER_SYM_CHARS;
const NEXT_CHARS = LOWER_CHARS + DIGIT_UPPER_SYM_CHARS;
const TWO_CHAR_LL = LOWER_CHARS.length * LOWER_CHARS.length;
const TWO_CHAR_LO = LOWER_CHARS.length * DIGIT_UPPER_SYM_CHARS.length;
const TWO_CHAR_ON = UPPER_SYM_CHARS.length * NEXT_CHARS.length;
const TWO_CHAR_TOTAL = TWO_CHAR_LL + TWO_CHAR_LO + TWO_CHAR_ON;

const RESERVED = new Set<string>([
  'arguments', 'as', 'async', 'await', 'break', 'case', 'catch', 'class',
  'const', 'continue', 'debugger', 'default', 'delete', 'do', 'else', 'enum',
  'eval', 'export', 'extends', 'false', 'finally', 'for', 'from', 'function',
  'get', 'if', 'implements', 'import', 'in', 'Infinity', 'instanceof',
  'interface', 'let', 'meta', 'NaN', 'new', 'null', 'of', 'package', 'private',
  'protected', 'public', 'return', 'set', 'static', 'super', 'switch',
  'target', 'this', 'throw', 'true', 'try', 'typeof', 'undefined', 'using',
  'var', 'void', 'while', 'with', 'yield',
]);

function nameAt(index: number): string {
  if (index < FIRST_CHARS.length) {
    return FIRST_CHARS[index]!;
  }
  const rem2 = index - FIRST_CHARS.length;
  if (rem2 < TWO_CHAR_LL) {
    const a = LOWER_CHARS[rem2 % LOWER_CHARS.length]!;
    const b = LOWER_CHARS[Math.floor(rem2 / LOWER_CHARS.length)]!;
    return a + b;
  }
  if (rem2 < TWO_CHAR_LL + TWO_CHAR_LO) {
    const k = rem2 - TWO_CHAR_LL;
    const a = LOWER_CHARS[k % LOWER_CHARS.length]!;
    const b = DIGIT_UPPER_SYM_CHARS[Math.floor(k / LOWER_CHARS.length)]!;
    return a + b;
  }
  if (rem2 < TWO_CHAR_TOTAL) {
    const k = rem2 - TWO_CHAR_LL - TWO_CHAR_LO;
    const a = UPPER_SYM_CHARS[k % UPPER_SYM_CHARS.length]!;
    const b = NEXT_CHARS[Math.floor(k / UPPER_SYM_CHARS.length)]!;
    return a + b;
  }
  let n = rem2 - TWO_CHAR_TOTAL;
  let out = FIRST_CHARS[n % FIRST_CHARS.length]!;
  n = Math.floor(n / FIRST_CHARS.length);
  out += NEXT_CHARS[n % NEXT_CHARS.length]!;
  n = Math.floor(n / NEXT_CHARS.length);
  out += NEXT_CHARS[n % NEXT_CHARS.length]!;
  n = Math.floor(n / NEXT_CHARS.length);
  while (n > 0) {
    n -= 1;
    out += NEXT_CHARS[n % NEXT_CHARS.length]!;
    n = Math.floor(n / NEXT_CHARS.length);
  }
  return out;
}

function makeScope(parent: Scope | null, isVarScope: boolean): Scope {
  const s: Scope = {
    parent,
    isVarScope,
    children: [],
    bindings: new Map(),
    forbidden: new Set(),
    declaredPinned: new Set(),
  };
  if (parent !== null) parent.children.push(s);
  return s;
}

function nearestVarScope(scope: Scope): Scope {
  let cur: Scope = scope;
  while (!cur.isVarScope && cur.parent !== null) cur = cur.parent;
  return cur;
}

function walkUpTo(from: Scope, stop: Scope, includeStop: boolean, fn: (s: Scope) => void): void {
  let cur: Scope | null = from;
  while (cur !== null) {
    if (cur === stop) {
      if (includeStop) fn(cur);
      return;
    }
    fn(cur);
    cur = cur.parent;
  }
}

/** Loads the TypeScript compiler module adjacent to `tscPath` (or via Node resolution). */
export function loadTypeScript(tscPath: string): TsApi {
  const candidates: string[] = [];
  if (tscPath) {
    const dirs: string[] = [dirname(resolve(tscPath))];
    if (existsSync(tscPath)) {
      const realDir = dirname(realpathSync(tscPath));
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
      return req(cand) as TsApi;
    }
  }
  try {
    const cwdReq = createRequire(resolve(process.cwd(), 'package.json'));
    return cwdReq('typescript') as TsApi;
  } catch {
    throw new Error(
      `Unable to resolve TypeScript compiler library from --tsc '${tscPath}'`,
    );
  }
}

/** Outcome of deterministically mangling a single ES module source string. */
export interface MangleResult {
  readonly code: string;
  readonly renamedCount: number;
  readonly bailedReason: string | null;
}

/**
 * Deterministically renames lexically scoped bindings in an ES module while
 * preserving all public exports, class names, properties, and import boundaries.
 */
export function mangleJs(
  ts: TsApi,
  src: string,
  fileName = 'module.js',
  pinnedImports?: ReadonlySet<string>,
): MangleResult {
  const SK = ts.SyntaxKind;
  const NF = ts.NodeFlags;
  const sf = ts.createSourceFile(
    fileName,
    src,
    ts.ScriptTarget.Latest!,
    true,
    ts.ScriptKind.JS!,
  );
  if (sf.parseDiagnostics && sf.parseDiagnostics.length > 0) {
    return { code: src, renamedCount: 0, bailedReason: 'parse-diagnostics' };
  }

  const root = makeScope(null, true);
  const refs: PendingRef[] = [];
  const allBindings: Binding[] = [];
  const classFieldNames = new Set<string>();
  const paramBodyPairs: Array<[Scope, Scope]> = [];
  let bail: string | null = null;

  const findExportMod = (node: TsNode | undefined): TsNode | undefined =>
    node?.modifiers?.find((m) => m.kind === SK.ExportKeyword);
  const hasDefaultMod = (node: TsNode | undefined): boolean =>
    Boolean(node?.modifiers?.some((m) => m.kind === SK.DefaultKeyword));

  const readIdent = (id: TsNode): { name: string; start: number; end: number } | null => {
    const name = id.text;
    if (name === undefined) {
      bail = 'missing-ident-text';
      return null;
    }
    const start = id.getStart(sf);
    const end = id.getEnd();
    if (src.slice(start, end) !== name) {
      bail = `escaped-ident:${name}`;
      return null;
    }
    return { name, start, end };
  };

  const declare = (
    id: TsNode,
    targetScope: Scope,
    declScope: Scope,
    kind: OccKind,
    isVar: boolean,
    pinned: boolean,
  ): Binding | null => {
    const info = readIdent(id);
    if (!info) return null;
    let b = targetScope.bindings.get(info.name);
    if (!b) {
      b = {
        name: info.name,
        scope: targetScope,
        firstPos: info.start,
        isVar,
        pinned,
        renamed: null,
        exportMod: null,
        isExportedFn: false,
        occs: [],
        declScopes: new Set(),
        refScopes: new Set([targetScope]),
      };
      targetScope.bindings.set(info.name, b);
      allBindings.push(b);
    } else if (pinned || b.isVar !== isVar) {
      b.pinned = true;
    }
    b.occs.push({ start: info.start, end: info.end, kind });
    b.declScopes.add(declScope);
    b.refScopes.add(declScope);
    return b;
  };

  const addRef = (id: TsNode, scope: Scope, kind: OccKind, pinTarget = false): void => {
    const info = readIdent(id);
    if (!info) return;
    if (info.name === 'eval') {
      bail = 'direct-eval';
      return;
    }
    refs.push({
      name: info.name,
      start: info.start,
      end: info.end,
      kind,
      scope,
      pinTarget,
    });
  };

  const visitBindingName = (
    node: TsNode,
    targetScope: Scope,
    exprScope: Scope,
    isVar: boolean,
    pinned: boolean,
  ): void => {
    if (bail) return;
    if (node.kind === SK.Identifier) {
      declare(node, targetScope, exprScope, 'plain', isVar, pinned);
      return;
    }
    if (node.kind === SK.ObjectBindingPattern || node.kind === SK.ArrayBindingPattern) {
      const isObj = node.kind === SK.ObjectBindingPattern;
      ts.forEachChild(node, (el) => {
        if (bail || el.kind !== SK.BindingElement) return;
        if (el.propertyName && el.propertyName.kind === SK.ComputedPropertyName) {
          visit(el.propertyName, exprScope);
        }
        if (el.name) {
          if (el.name.kind === SK.Identifier) {
            const isShort = isObj && !el.propertyName && !el.dotDotDotToken;
            declare(el.name, targetScope, exprScope, isShort ? 'shorthand' : 'plain', isVar, pinned);
          } else {
            visitBindingName(el.name, targetScope, exprScope, isVar, pinned);
          }
        }
        if (el.initializer) {
          visit(el.initializer, exprScope);
        }
      });
      return;
    }
    bail = `unexpected-binding-kind:${node.kind}`;
  };

  const visitFnLike = (node: TsNode, outer: Scope, isArrow: boolean): void => {
    const paramScope = makeScope(outer, false);
    const bodyScope = makeScope(paramScope, true);
    paramBodyPairs.push([paramScope, bodyScope]);
    if (!isArrow) {
      paramScope.forbidden.add('arguments');
      paramScope.declaredPinned.add('arguments');
    }
    if (node.parameters) {
      for (const p of node.parameters) {
        if (bail) return;
        if (p.name) visitBindingName(p.name, paramScope, paramScope, false, false);
        if (p.initializer) visit(p.initializer, paramScope);
      }
    }
    if (node.body) {
      if (node.body.kind === SK.Block && node.body.statements) {
        for (const st of node.body.statements) visit(st, bodyScope);
      } else {
        visit(node.body, bodyScope);
      }
    }
  };

  const visitPropertyName = (name: TsNode | undefined, scope: Scope): void => {
    if (name && name.kind === SK.ComputedPropertyName) {
      visit(name, scope);
    }
  };

  const visit = (node: TsNode, scope: Scope): void => {
    if (bail) return;
    const k = node.kind;

    if (k === SK.WithStatement) {
      bail = 'with-statement';
      return;
    }

    if (k === SK.Identifier) {
      const p = node.parent;
      if (!p) {
        bail = 'orphan-ident';
        return;
      }
      const pk = p.kind;
      // Non-variable identifier positions (property keys, labels, meta, import/export keys).
      if (
        (pk === SK.PropertyAccessExpression && p.name === node) ||
        (pk === SK.PropertyAssignment && p.name === node) ||
        (pk === SK.MethodDeclaration && p.name === node) ||
        (pk === SK.PropertyDeclaration && p.name === node) ||
        (pk === SK.GetAccessor && p.name === node) ||
        (pk === SK.SetAccessor && p.name === node) ||
        (pk === SK.BindingElement && p.propertyName === node) ||
        (pk === SK.ImportSpecifier && p.propertyName === node) ||
        (pk === SK.ImportAttribute && p.name === node) ||
        (pk === SK.NamespaceExport && p.name === node) ||
        (pk === SK.LabeledStatement && p.label === node) ||
        (pk === SK.BreakStatement && p.label === node) ||
        (pk === SK.ContinueStatement && p.label === node) ||
        (pk === SK.MetaProperty && p.name === node)
      ) {
        return;
      }
      // Declaration nodes should all be handled explicitly by their parent case below.
      if (
        (pk === SK.VariableDeclaration && p.name === node) ||
        (pk === SK.Parameter && p.name === node) ||
        (pk === SK.BindingElement && p.name === node) ||
        (pk === SK.FunctionDeclaration && p.name === node) ||
        (pk === SK.FunctionExpression && p.name === node) ||
        (pk === SK.ClassDeclaration && p.name === node) ||
        (pk === SK.ClassExpression && p.name === node) ||
        pk === SK.ImportClause ||
        pk === SK.NamespaceImport ||
        pk === SK.ImportSpecifier ||
        pk === SK.ExportSpecifier ||
        (pk === SK.ShorthandPropertyAssignment && p.name === node)
      ) {
        bail = `unhandled-decl-ident:${pk}`;
        return;
      }
      addRef(node, scope, 'plain', pk === SK.DeleteExpression);
      return;
    }

    if (k === SK.ShorthandPropertyAssignment) {
      if (node.name && node.name.kind === SK.Identifier) {
        addRef(node.name, scope, 'shorthand');
      }
      if (node.objectAssignmentInitializer) {
        visit(node.objectAssignmentInitializer, scope);
      }
      return;
    }

    if (k === SK.VariableDeclaration) {
      const list = node.parent;
      const isLex = Boolean(list && list.kind === SK.VariableDeclarationList && (list.flags & NF.BlockScoped!) !== 0);
      const isConst = Boolean(list && list.kind === SK.VariableDeclarationList && (list.flags & NF.Const!) !== 0);
      const isVar = !isLex;
      const stmt = list?.parent;
      const expMod = stmt?.kind === SK.VariableStatement ? findExportMod(stmt) : undefined;
      const canAliasExport = Boolean(
        expMod &&
          isConst &&
          scope === root &&
          list?.declarations?.length === 1 &&
          node.name?.kind === SK.Identifier,
      );
      const pinned = Boolean(expMod) && !canAliasExport;
      const target = isVar ? nearestVarScope(scope) : scope;
      if (node.name) {
        if (canAliasExport && expMod) {
          const b = declare(node.name, target, scope, 'plain', false, false);
          if (b) b.exportMod = { start: expMod.getStart(sf), end: expMod.getEnd() };
        } else {
          visitBindingName(node.name, target, scope, isVar, pinned);
        }
      }
      if (node.initializer) visit(node.initializer, scope);
      return;
    }

    if (k === SK.FunctionDeclaration) {
      const expMod = findExportMod(node);
      const canAliasExport = Boolean(
        expMod && !hasDefaultMod(node) && scope === root && node.name?.kind === SK.Identifier,
      );
      const pinned = (Boolean(expMod) && !canAliasExport) || node.parent?.kind === SK.IfStatement;
      if (node.name && node.name.kind === SK.Identifier) {
        const b = declare(node.name, scope, scope, 'plain', false, pinned);
        if (b && canAliasExport && expMod) {
          b.exportMod = { start: expMod.getStart(sf), end: expMod.getEnd() };
          b.isExportedFn = true;
        }
      }
      visitFnLike(node, scope, false);
      return;
    }

    if (k === SK.FunctionExpression) {
      let outer = scope;
      if (node.name && node.name.kind === SK.Identifier) {
        outer = makeScope(scope, false);
        declare(node.name, outer, outer, 'plain', false, false);
      }
      visitFnLike(node, outer, false);
      return;
    }

    if (k === SK.ArrowFunction) {
      visitFnLike(node, scope, true);
      return;
    }

    if (k === SK.MethodDeclaration || k === SK.GetAccessor || k === SK.SetAccessor) {
      visitPropertyName(node.name, scope);
      visitFnLike(node, scope, false);
      return;
    }

    if (k === SK.Constructor) {
      visitFnLike(node, scope, false);
      return;
    }

    if (k === SK.PropertyDeclaration) {
      if (node.name?.kind === SK.Identifier && node.name.text) {
        classFieldNames.add(node.name.text);
      }
      visitPropertyName(node.name, scope);
      if (node.initializer) visit(node.initializer, scope);
      return;
    }

    if (k === SK.ClassDeclaration) {
      if (node.name && node.name.kind === SK.Identifier) {
        // Keep class names readable for `constructor.name` and custom elements.
        declare(node.name, scope, scope, 'plain', false, true);
      }
      if (node.heritageClauses) {
        for (const hc of node.heritageClauses) visit(hc, scope);
      }
      if (node.members) {
        for (const m of node.members) visit(m, scope);
      }
      return;
    }

    if (k === SK.ClassExpression) {
      let inner = scope;
      if (node.name && node.name.kind === SK.Identifier) {
        inner = makeScope(scope, false);
        declare(node.name, inner, inner, 'plain', false, true);
      }
      if (node.heritageClauses) {
        for (const hc of node.heritageClauses) visit(hc, inner);
      }
      if (node.members) {
        for (const m of node.members) visit(m, inner);
      }
      return;
    }

    if (k === SK.ClassStaticBlockDeclaration) {
      const staticScope = makeScope(scope, true);
      if (node.body?.statements) {
        for (const st of node.body.statements) visit(st, staticScope);
      }
      return;
    }

    if (k === SK.ImportClause) {
      if (node.name && node.name.kind === SK.Identifier) {
        const pin = Boolean(pinnedImports?.has('default'));
        declare(node.name, root, root, 'plain', false, pin);
      }
      ts.forEachChild(node, (ch) => {
        if (ch !== node.name) visit(ch, root);
      });
      return;
    }

    if (k === SK.NamespaceImport) {
      if (node.name && node.name.kind === SK.Identifier) {
        declare(node.name, root, root, 'plain', false, false);
      }
      return;
    }

    if (k === SK.ImportSpecifier) {
      if (node.name && node.name.kind === SK.Identifier) {
        const remote = node.propertyName?.text ?? node.name.text ?? '';
        const pin = Boolean(pinnedImports?.has(remote));
        declare(node.name, root, root, node.propertyName ? 'plain' : 'import', false, pin);
      }
      return;
    }

    if (k === SK.ExportDeclaration) {
      // Re-exports (`export ... from '...'`) never reference local bindings.
      if (node.moduleSpecifier) return;
      ts.forEachChild(node, (ch) => visit(ch, root));
      return;
    }

    if (k === SK.ExportSpecifier) {
      const local = node.propertyName ?? node.name;
      if (local && local.kind === SK.Identifier) {
        addRef(local, root, 'plain', true);
      }
      return;
    }

    if (k === SK.ExportAssignment) {
      if (node.expression) {
        if (node.expression.kind === SK.Identifier) {
          addRef(node.expression, root, 'plain', true);
        } else {
          visit(node.expression, root);
        }
      }
      return;
    }

    if (k === SK.CatchClause) {
      const catchScope = makeScope(scope, false);
      if (node.variableDeclaration?.name) {
        visitBindingName(node.variableDeclaration.name, catchScope, catchScope, false, false);
      }
      if (node.block) {
        const blockScope = makeScope(catchScope, false);
        paramBodyPairs.push([catchScope, blockScope]);
        if (node.block.statements) {
          for (const st of node.block.statements) visit(st, blockScope);
        }
      }
      return;
    }

    if (
      k === SK.Block ||
      k === SK.ForStatement ||
      k === SK.ForInStatement ||
      k === SK.ForOfStatement ||
      k === SK.CaseBlock
    ) {
      const child = makeScope(scope, false);
      ts.forEachChild(node, (ch) => visit(ch, child));
      return;
    }

    ts.forEachChild(node, (ch) => visit(ch, scope));
  };

  visit(sf, root);
  if (bail) {
    return { code: src, renamedCount: 0, bailedReason: bail };
  }

  // In ES2022, a function body or catch block cannot redeclare a parameter/catch
  // binding name directly (even when the parameter is unused in the body).
  for (const [paramScope, bodyScope] of paramBodyPairs) {
    for (const pb of paramScope.bindings.values()) {
      pb.refScopes.add(bodyScope);
      const bb = bodyScope.bindings.get(pb.name);
      if (bb) {
        pb.pinned = true;
        bb.pinned = true;
      }
    }
  }

  // Pin any `var` whose hoisting path crosses a same-named lexical binding.
  for (const b of allBindings) {
    if (!b.isVar) continue;
    for (const ds of b.declScopes) {
      walkUpTo(ds, b.scope, false, (s) => {
        const other = s.bindings.get(b.name);
        if (other) {
          b.pinned = true;
          other.pinned = true;
        }
      });
    }
  }

  // Pass 2: resolve all references; mark unresolved globals forbidden along path to root.
  for (const r of refs) {
    let cur: Scope | null = r.scope;
    let found: Binding | undefined;
    while (cur !== null) {
      found = cur.bindings.get(r.name);
      if (found) break;
      cur = cur.parent;
    }
    if (found) {
      found.occs.push({ start: r.start, end: r.end, kind: r.kind });
      found.refScopes.add(r.scope);
      if (r.pinTarget) found.pinned = true;
    } else {
      walkUpTo(r.scope, root, true, (s) => {
        s.forbidden.add(r.name);
      });
    }
  }

  const savingsFor = (b: Binding, newLen: number): number => {
    let plain = 0;
    let short = 0;
    let imp = 0;
    for (const o of b.occs) {
      if (o.kind === 'plain') plain += 1;
      else if (o.kind === 'shorthand') short += 1;
      else imp += 1;
    }
    // Packed ESM strips `: ` to `:` (+1 + newLen); imports add ` as a` (+4 + newLen).
    // Aliasing `export const`/`function` drops `export ` (-7) and appends `a as orig,`
    // (+newLen + orig.length + 5), so net overhead is `orig.length + newLen - 2`;
    // only exports referenced internally (`plain >= 2`) actually save bytes.
    const expCost = b.exportMod !== null ? b.name.length + newLen - 2 : 0;
    return plain * (b.name.length - newLen) - short * (1 + newLen) - imp * (4 + newLen) - expCost;
  };

  // Pre-pin 1-char or non-profitable bindings before allocating any names.
  for (const b of allBindings) {
    if (b.pinned) continue;
    if (b.name.length <= 1 || savingsFor(b, 1) <= 0) {
      b.pinned = true;
    }
  }

  // Pass 3: reserve pinned binding names along every path from reference to declaration.
  for (const b of allBindings) {
    if (!b.pinned) continue;
    b.scope.declaredPinned.add(b.name);
    b.scope.forbidden.add(b.name);
    for (const rs of b.refScopes) {
      walkUpTo(rs, b.scope, true, (s) => {
        s.forbidden.add(b.name);
      });
    }
  }

  // Track every pinned/chosen binding and class field name file-wide so exported
  // function locals stay unshadowed (`esm_bundle.rs` conservatively rejects
  // shadowed mutable/function exports).
  const allPinnedNames = new Set<string>(classFieldNames);
  for (const b of allBindings) {
    if (b.pinned) allPinnedNames.add(b.name);
  }

  // Pass 4: deterministic bottom-up DFS allocation (inner scopes first so every
  // function body reuses the same hot 1-char names `e, t, n, r, ...` for LZ77/Huffman
  // compression; outer bindings skip every name already chosen along `pathScopes`).
  const isValidName = (b: Binding, cand: string, pathScopes: readonly Scope[]): boolean => {
    if (RESERVED.has(cand) || b.scope.forbidden.has(cand)) return false;
    if (b.isExportedFn) {
      return !allPinnedNames.has(cand);
    }
    for (const s of pathScopes) {
      if (s.declaredPinned.has(cand)) return false;
    }
    return true;
  };

  const allocateScope = (scope: Scope): void => {
    for (const ch of scope.children) {
      allocateScope(ch);
    }
    const cands: Binding[] = [];
    for (const b of scope.bindings.values()) {
      if (!b.pinned) cands.push(b);
    }
    cands.sort((a, b) => b.occs.length - a.occs.length || a.firstPos - b.firstPos);
    let nextIdx = 0;
    let nextExpFnIdx = 0;
    for (const b of cands) {
      const pathSet = new Set<Scope>();
      if (!b.isExportedFn) {
        for (const rs of b.refScopes) {
          walkUpTo(rs, scope, false, (s) => {
            pathSet.add(s);
          });
        }
      }
      const pathScopes = b.isExportedFn ? [] : Array.from(pathSet);
      let idx: number;
      if (b.isExportedFn) {
        while (!isValidName(b, nameAt(nextExpFnIdx), pathScopes)) {
          nextExpFnIdx += 1;
        }
        idx = nextExpFnIdx;
        nextExpFnIdx += 1;
      } else {
        // Advance past names already forbidden in `scope` itself; if a candidate is
        // only blocked by a descendant's `declaredPinned`, leave `nextIdx` for siblings.
        while (true) {
          const probe = nameAt(nextIdx);
          if (!RESERVED.has(probe) && !scope.forbidden.has(probe)) break;
          nextIdx += 1;
        }
        idx = nextIdx;
      }
      let chosen = '';
      while (true) {
        const probe = nameAt(idx);
        if (isValidName(b, probe, pathScopes)) {
          chosen = probe;
          break;
        }
        idx += 1;
      }
      if (savingsFor(b, chosen.length) <= 0 && isValidName(b, b.name, pathScopes)) {
        chosen = b.name;
      }
      if (chosen !== b.name) {
        b.renamed = chosen;
      }
      scope.forbidden.add(chosen);
      scope.declaredPinned.add(chosen);
      allPinnedNames.add(chosen);
    }
  };
  allocateScope(root);

  // Pass 5: splice non-overlapping identifier edits in source order.
  const edits: Array<{ start: number; end: number; text: string }> = [];
  const trailingExports: Array<{ pos: number; local: string; exported: string }> = [];
  let renamedCount = 0;
  for (const b of allBindings) {
    if (b.renamed === null) continue;
    renamedCount += 1;
    if (b.exportMod !== null) {
      edits.push({ start: b.exportMod.start, end: b.exportMod.end, text: '' });
      trailingExports.push({ pos: b.firstPos, local: b.renamed, exported: b.name });
    }
    for (const o of b.occs) {
      const text =
        o.kind === 'shorthand'
          ? `${b.name}:${b.renamed}`
          : o.kind === 'import'
            ? `${b.name} as ${b.renamed}`
            : b.renamed;
      edits.push({ start: o.start, end: o.end, text });
    }
  }
  let mangledCode = src;
  if (edits.length > 0) {
    edits.sort((a, b) => a.start - b.start || a.end - b.end);
    const parts: string[] = [];
    let cursor = 0;
    for (const ed of edits) {
      if (ed.start < cursor) {
        return { code: src, renamedCount: 0, bailedReason: `overlapping-edit:${ed.start}` };
      }
      parts.push(src.slice(cursor, ed.start), ed.text);
      cursor = ed.end;
    }
    parts.push(src.slice(cursor));
    if (trailingExports.length > 0) {
      trailingExports.sort((a, b) => a.pos - b.pos);
      const list = trailingExports.map((e) => `${e.local} as ${e.exported}`).join(',');
      parts.push(`\nexport{${list}};\n`);
    }
    mangledCode = parts.join('');
  }

  // Pass 6: fail-closed deterministic ES2022 AST compaction (inside-function
  // `const`->`let`, adjacent declaration merging, `!0`/`!1`/`void 0`/`!!x`,
  // single-statement block brace dropping, and per-class `#private` mangling).
  // Preserves all exported `const`/`let` forms and `esm_bundle.rs` invariants.
  const hasShadowedBoolean = allBindings.some((b) => b.name === 'Boolean');
  const hasShadowedUndefined = allBindings.some((b) => b.name === 'undefined');
  const aliasedExportLocals = new Set<string>(trailingExports.map((e) => e.local));
  const compacted = compactAst(
    ts,
    mangledCode,
    fileName,
    hasShadowedBoolean,
    hasShadowedUndefined,
    aliasedExportLocals,
  );
  return { code: compacted, renamedCount, bailedReason: null };
}

function spliceNonOverlapping(
  src: string,
  edits: Array<{ start: number; end: number; text: string }>,
): string | null {
  if (edits.length === 0) return src;
  edits.sort((a, b) => a.start - b.start || a.end - b.end);
  const parts: string[] = [];
  let cursor = 0;
  for (const ed of edits) {
    if (ed.start < cursor) return null;
    parts.push(src.slice(cursor, ed.start), ed.text);
    cursor = ed.end;
  }
  parts.push(src.slice(cursor));
  return parts.join('');
}

function compactAst(
  ts: TsApi,
  src: string,
  fileName: string,
  hasShadowedBoolean: boolean,
  hasShadowedUndefined: boolean,
  aliasedExportLocals: ReadonlySet<string>,
): string {
  const SK = ts.SyntaxKind;
  const NF = ts.NodeFlags;

  const isFnBoundary = (k: number): boolean =>
    k === SK.FunctionDeclaration ||
    k === SK.FunctionExpression ||
    k === SK.ArrowFunction ||
    k === SK.MethodDeclaration ||
    k === SK.Constructor ||
    k === SK.GetAccessor ||
    k === SK.SetAccessor;

  const needsUnaryParentParens = (node: TsNode): boolean => {
    const p = node.parent;
    if (!p) return false;
    const pk = p.kind;
    if (pk === SK.PropertyAccessExpression && p.expression === node) return true;
    if (pk === SK.ElementAccessExpression && p.expression === node) return true;
    if (pk === SK.CallExpression && p.expression === node) return true;
    if (pk === SK.NewExpression && p.expression === node) return true;
    if (pk === SK.TaggedTemplateExpression && p.tag === node) return true;
    if (
      pk === SK.BinaryExpression &&
      p.operatorToken?.kind === SK.AsteriskAsteriskToken &&
      p.left === node
    ) {
      return true;
    }
    return false;
  };

  const isNonExprMemberName = (node: TsNode): boolean => {
    const p = node.parent;
    if (!p) return false;
    const pk = p.kind;
    return (
      (pk === SK.PropertyAccessExpression && p.name === node) ||
      (pk === SK.PropertyAssignment && p.name === node) ||
      (pk === SK.ShorthandPropertyAssignment && p.name === node) ||
      (pk === SK.MethodDeclaration && p.name === node) ||
      (pk === SK.PropertyDeclaration && p.name === node) ||
      (pk === SK.GetAccessor && p.name === node) ||
      (pk === SK.SetAccessor && p.name === node) ||
      (pk === SK.BindingElement && p.propertyName === node) ||
      (pk === SK.ImportSpecifier && p.propertyName === node) ||
      (pk === SK.ExportSpecifier && p.propertyName === node)
    );
  };

  const isAssignmentOp = (k: number | undefined): boolean =>
    k === SK.EqualsToken ||
    k === SK.PlusEqualsToken ||
    k === SK.MinusEqualsToken ||
    k === SK.AsteriskEqualsToken ||
    k === SK.AsteriskAsteriskEqualsToken ||
    k === SK.SlashEqualsToken ||
    k === SK.PercentEqualsToken ||
    k === SK.LessThanLessThanEqualsToken ||
    k === SK.GreaterThanGreaterThanEqualsToken ||
    k === SK.GreaterThanGreaterThanGreaterThanEqualsToken ||
    k === SK.AmpersandEqualsToken ||
    k === SK.BarEqualsToken ||
    k === SK.CaretEqualsToken ||
    k === SK.AmpersandAmpersandEqualsToken ||
    k === SK.BarBarEqualsToken ||
    k === SK.QuestionQuestionEqualsToken;

  const isSimpleUnaryOperand = (arg: TsNode): boolean => {
    const k = arg.kind;
    return (
      k === SK.Identifier ||
      k === SK.PropertyAccessExpression ||
      k === SK.ElementAccessExpression ||
      k === SK.CallExpression ||
      k === SK.ParenthesizedExpression ||
      k === SK.ThisKeyword
    );
  };

  const isSimpleNewTarget = (expr: TsNode | undefined): boolean => {
    if (!expr) return false;
    if (expr.kind === SK.Identifier) return true;
    if (expr.kind === SK.PropertyAccessExpression) return isSimpleNewTarget(expr.expression);
    return false;
  };

  const isVoidZero = (expr: TsNode | undefined): boolean =>
    Boolean(
      expr &&
      expr.kind === SK.VoidExpression &&
      expr.expression?.kind === SK.NumericLiteral &&
      expr.expression.text === '0',
    );

  // Micro-pass 6a: literals (`true`->`!0`, `false`->`!1`, `undefined`->`void 0`,
  // `return undefined`->`return`, `()=>undefined`->`()=>{}`, zero-arg `new Ctor()`->`new Ctor`),
  // `Boolean(x)`->`!!x`, inside-function `const`->`let`, and per-class `#private` mangling.
  let cur = src;
  {
    const sf = ts.createSourceFile(fileName, cur, ts.ScriptTarget.Latest!, true, ts.ScriptKind.JS!);
    if (sf.parseDiagnostics && sf.parseDiagnostics.length > 0) return src;
    const edits: Array<{ start: number; end: number; text: string }> = [];
    const classes: TsNode[] = [];

    const isUndefRef = (node: TsNode | undefined): boolean => {
      if (hasShadowedUndefined || !node) return false;
      if (isVoidZero(node)) return true;
      return node.kind === SK.Identifier && node.text === 'undefined';
    };

    const visit6a = (node: TsNode, fnDepth: number): void => {
      const k = node.kind;
      if (k === SK.ReturnStatement && isUndefRef(node.expression)) {
        const expr = node.expression!;
        edits.push({ start: node.getStart(sf), end: expr.getEnd(), text: 'return' });
        return;
      }
      if (k === SK.ArrowFunction && isUndefRef(node.body)) {
        const body = node.body!;
        edits.push({ start: body.getStart(sf), end: body.getEnd(), text: '{}' });
        for (const p of node.parameters ?? []) visit6a(p, fnDepth + 1);
        return;
      }
      if (
        k === SK.NewExpression &&
        node.arguments &&
        node.arguments.length === 0 &&
        isSimpleNewTarget(node.expression) &&
        !needsUnaryParentParens(node)
      ) {
        const eEnd = node.expression!.getEnd();
        const nEnd = node.getEnd();
        if (cur.slice(eEnd, nEnd).trim() === '()') {
          edits.push({ start: eEnd, end: nEnd, text: '' });
        }
      }
      if (k === SK.TrueKeyword || k === SK.FalseKeyword) {
        if (!isNonExprMemberName(node) && !needsUnaryParentParens(node)) {
          edits.push({
            start: node.getStart(sf),
            end: node.getEnd(),
            text: k === SK.TrueKeyword ? '!0' : '!1',
          });
        }
        return;
      }
      if (!hasShadowedUndefined && k === SK.Identifier && node.text === 'undefined') {
        const p = node.parent;
        if (p) {
          const pk = p.kind;
          const isNonRef =
            isNonExprMemberName(node) ||
            (pk === SK.BindingElement && p.name === node) ||
            (pk === SK.VariableDeclaration && p.name === node) ||
            (pk === SK.Parameter && p.name === node) ||
            (pk === SK.ImportSpecifier && p.name === node) ||
            (pk === SK.ExportSpecifier && p.name === node) ||
            (pk === SK.LabeledStatement && p.label === node) ||
            (pk === SK.BreakStatement && p.label === node) ||
            (pk === SK.ContinueStatement && p.label === node) ||
            pk === SK.DeleteExpression ||
            pk === SK.PrefixUnaryExpression ||
            pk === SK.PostfixUnaryExpression ||
            (pk === SK.BinaryExpression && p.left === node && isAssignmentOp(p.operatorToken?.kind));
          if (!isNonRef && !needsUnaryParentParens(node)) {
            edits.push({ start: node.getStart(sf), end: node.getEnd(), text: 'void 0' });
            return;
          }
        }
      }
      if (
        !hasShadowedBoolean &&
        k === SK.CallExpression &&
        !node.questionDotToken &&
        node.expression?.kind === SK.Identifier &&
        node.expression.text === 'Boolean' &&
        node.arguments?.length === 1 &&
        node.arguments[0]!.kind !== SK.SpreadElement &&
        !needsUnaryParentParens(node)
      ) {
        const arg = node.arguments[0]!;
        const exprStart = node.expression.getStart(sf);
        const exprEnd = node.expression.getEnd();
        const argStart = arg.getStart(sf);
        const argEnd = arg.getEnd();
        const nodeEnd = node.getEnd();
        if (cur.slice(argEnd, nodeEnd).trim() === ')') {
          if (isSimpleUnaryOperand(arg)) {
            edits.push({ start: exprStart, end: argStart, text: '!!' });
            edits.push({ start: argEnd, end: nodeEnd, text: '' });
          } else {
            edits.push({ start: exprStart, end: exprEnd, text: '!!' });
          }
        }
        visit6a(arg, fnDepth);
        return;
      }
      if (k === SK.VariableDeclarationList && (node.flags & NF.Const!) !== 0 && fnDepth > 0) {
        const s = node.getStart(sf);
        if (cur.slice(s, s + 5) === 'const') {
          edits.push({ start: s, end: s + 5, text: 'let' });
        }
      }
      if (k === SK.ClassDeclaration || k === SK.ClassExpression) {
        classes.push(node);
      }
      const nextDepth = isFnBoundary(k) ? fnDepth + 1 : fnDepth;
      ts.forEachChild(node, (ch) => visit6a(ch, nextDepth));
    };
    visit6a(sf, 0);

    // Per-class private identifier mangling (skip classes containing nested classes
    // so cross-class outer `#field` references never alias).
    for (const cls of classes) {
      let hasNestedClass = false;
      const declared = new Set<string>();
      for (const m of cls.members ?? []) {
        if (m.name?.kind === SK.PrivateIdentifier && m.name.text) {
          declared.add(m.name.text);
        }
      }
      if (declared.size === 0) continue;
      const occs = new Map<string, Array<{ start: number; end: number }>>();
      const walkCls = (n: TsNode): void => {
        if (hasNestedClass) return;
        if (n !== cls && (n.kind === SK.ClassDeclaration || n.kind === SK.ClassExpression)) {
          hasNestedClass = true;
          return;
        }
        if (n.kind === SK.PrivateIdentifier && n.text) {
          if (!declared.has(n.text)) {
            hasNestedClass = true;
            return;
          }
          let arr = occs.get(n.text);
          if (!arr) {
            arr = [];
            occs.set(n.text, arr);
          }
          arr.push({ start: n.getStart(sf), end: n.getEnd() });
        }
        ts.forEachChild(n, walkCls);
      };
      walkCls(cls);
      if (hasNestedClass || occs.size === 0) continue;
      const sorted = Array.from(occs.entries()).sort(
        (a, b) => b[1].length - a[1].length || a[1][0]!.start - b[1][0]!.start,
      );
      // Reserve every declared private name so an allocated candidate can never
      // collide with an existing unrenamed short/2-char private member (e.g. `#xy`
      // in classes declaring >54 private members).
      const usedPriv = new Set<string>(declared);
      let idx = 0;
      for (const [name, list] of sorted) {
        if (name.length <= 2) continue;
        let cand = '';
        while (true) {
          const probe = `#${nameAt(idx)}`;
          idx += 1;
          if (!usedPriv.has(probe)) {
            cand = probe;
            break;
          }
        }
        if (cand.length < name.length) {
          usedPriv.add(cand);
          for (const o of list) edits.push({ start: o.start, end: o.end, text: cand });
        }
      }
    }

    const next = spliceNonOverlapping(cur, edits);
    if (next === null) return src;
    cur = next;
  }

  // Micro-pass 6b: merge consecutive non-exported `let`/`const` VariableStatements
  // inside function blocks and at module top level (keeping `export` statements and
  // `clients/web/theme/dist/theme.js` `THEME_STORAGE_KEY` untouched for `extract_theme_bootstrap`).
  {
    const sf = ts.createSourceFile(fileName, cur, ts.ScriptTarget.Latest!, true, ts.ScriptKind.JS!);
    if (sf.parseDiagnostics && sf.parseDiagnostics.length > 0) return src;
    const edits: Array<{ start: number; end: number; text: string }> = [];
    const isThemeFile = fileName.endsWith('theme/dist/theme.js') || fileName.endsWith('/theme.js');
    const isProtectedTopDecl = (st: TsNode): boolean => {
      if (st.modifiers?.some((m) => m.kind === SK.ExportKeyword)) return true;
      if (!isThemeFile) return false;
      const decls = st.declarationList?.declarations ?? [];
      for (const d of decls) {
        if (d.name?.kind === SK.Identifier && d.name.text && aliasedExportLocals.has(d.name.text)) {
          return true;
        }
      }
      return false;
    };
    const visit6b = (node: TsNode, fnDepth: number): void => {
      const isTop = node.kind === SK.SourceFile;
      if ((isTop || (node.kind === SK.Block && fnDepth > 0)) && node.statements) {
        const sts = node.statements;
        for (let i = 0; i + 1 < sts.length; i += 1) {
          const a = sts[i]!;
          const b = sts[i + 1]!;
          if (a.kind !== SK.VariableStatement || b.kind !== SK.VariableStatement) continue;
          if (isTop && (isProtectedTopDecl(a) || isProtectedTopDecl(b))) continue;
          const aDl = a.declarationList;
          const bDl = b.declarationList;
          if (!aDl || !bDl || !bDl.declarations?.length) continue;
          const fa = aDl.flags & (NF.Const! | NF.Let!);
          const fb = bDl.flags & (NF.Const! | NF.Let!);
          if (fa === 0 || fa !== fb) continue;
          const aEnd = a.getEnd();
          const aSemi = cur[aEnd - 1] === ';' ? aEnd - 1 : aEnd;
          const bFirstStart = bDl.declarations[0]!.getStart(sf);
          if (bFirstStart > aSemi) {
            edits.push({ start: aSemi, end: bFirstStart, text: ',' });
          }
        }
      }
      const nextDepth = isFnBoundary(node.kind) ? fnDepth + 1 : fnDepth;
      ts.forEachChild(node, (ch) => visit6b(ch, nextDepth));
    };
    visit6b(sf, 0);
    const next = spliceNonOverlapping(cur, edits);
    if (next === null) return src;
    cur = next;
  }

  // Micro-pass 6c: drop redundant `{}` around single statements in `if`/`else`/`for`/`while`
  // while preserving dangling-else safety and statement-terminating semicolons.
  {
    const sf = ts.createSourceFile(fileName, cur, ts.ScriptTarget.Latest!, true, ts.ScriptKind.JS!);
    if (sf.parseDiagnostics && sf.parseDiagnostics.length > 0) return src;
    const edits: Array<{ start: number; end: number; text: string }> = [];

    const isSafeSingleStmt = (s: TsNode, hasTrailingElse: boolean): boolean => {
      const k = s.kind;
      if (
        k === SK.ExpressionStatement ||
        k === SK.ReturnStatement ||
        k === SK.ThrowStatement ||
        k === SK.BreakStatement ||
        k === SK.ContinueStatement ||
        k === SK.TryStatement ||
        k === SK.SwitchStatement ||
        k === SK.DoStatement
      ) {
        return true;
      }
      if (hasTrailingElse) return false;
      return (
        k === SK.IfStatement ||
        k === SK.ForStatement ||
        k === SK.ForInStatement ||
        k === SK.ForOfStatement ||
        k === SK.WhileStatement
      );
    };

    const stmtNeedsSemi = (s: TsNode, text: string): boolean => {
      const k = s.kind;
      if (
        k === SK.ExpressionStatement ||
        k === SK.ReturnStatement ||
        k === SK.ThrowStatement ||
        k === SK.BreakStatement ||
        k === SK.ContinueStatement ||
        k === SK.DoStatement
      ) {
        return !text.trimEnd().endsWith(';');
      }
      return false;
    };

    const tryDropBlock = (blk: TsNode | undefined, isElse: boolean, hasTrailingElse: boolean): void => {
      if (!blk || blk.kind !== SK.Block || !blk.statements?.length) return;
      const bs = blk.getStart(sf);
      const be = blk.getEnd();
      if (cur[bs] !== '{' || cur[be - 1] !== '}') return;
      if (blk.statements.length === 1) {
        const inner = blk.statements[0]!;
        if (!isSafeSingleStmt(inner, hasTrailingElse)) return;
        const innerText = cur.slice(inner.getStart(sf), inner.getEnd());
        const needSemi = stmtNeedsSemi(inner, innerText);
        edits.push({ start: bs, end: bs + 1, text: isElse ? ' ' : '' });
        edits.push({ start: be - 1, end: be, text: needSemi ? ';' : '' });
        return;
      }
      // Collapse multi-statement expression-only blocks into a comma expression (`if(c)a(),b();`).
      if (blk.statements.every((s) => s.kind === SK.ExpressionStatement && s.expression)) {
        const firstExpr = blk.statements[0]!.expression!;
        const firstTxt = cur.slice(firstExpr.getStart(sf), firstExpr.getEnd()).trimStart();
        if (
          firstTxt.startsWith('{') ||
          firstTxt.startsWith('function') ||
          firstTxt.startsWith('class') ||
          firstTxt.startsWith('let')
        ) {
          return;
        }
        edits.push({ start: bs, end: bs + 1, text: isElse ? ' ' : '' });
        for (let i = 0; i + 1 < blk.statements.length; i += 1) {
          const st = blk.statements[i]!;
          const stEnd = st.getEnd();
          const semiPos = cur[stEnd - 1] === ';' ? stEnd - 1 : stEnd;
          const nextStart = blk.statements[i + 1]!.getStart(sf);
          edits.push({ start: semiPos, end: nextStart, text: ',' });
        }
        const last = blk.statements[blk.statements.length - 1]!;
        const lastTxt = cur.slice(last.getStart(sf), last.getEnd());
        edits.push({ start: be - 1, end: be, text: lastTxt.trimEnd().endsWith(';') ? '' : ';' });
      }
    };

    const visit6c = (node: TsNode): void => {
      const k = node.kind;
      if (k === SK.IfStatement) {
        tryDropBlock(node.thenStatement, false, Boolean(node.elseStatement));
        tryDropBlock(node.elseStatement, true, false);
      } else if (
        k === SK.ForStatement ||
        k === SK.ForInStatement ||
        k === SK.ForOfStatement ||
        k === SK.WhileStatement
      ) {
        tryDropBlock(node.statement, false, false);
      }
      ts.forEachChild(node, visit6c);
    };
    visit6c(sf);
    const next = spliceNonOverlapping(cur, edits);
    if (next === null) return src;
    cur = next;
  }

  // Micro-pass 6d: rewrite `if(c)e1;else e2;` -> `c?e1:e2;` when both branches are
  // simple expression statements (shorter and eliminates `if`/`else` keywords).
  {
    const sf = ts.createSourceFile(fileName, cur, ts.ScriptTarget.Latest!, true, ts.ScriptKind.JS!);
    if (sf.parseDiagnostics && sf.parseDiagnostics.length > 0) return src;
    const edits: Array<{ start: number; end: number; text: string }> = [];
    const isSafeTernaryCond = (expr: TsNode | undefined): boolean => {
      if (!expr) return false;
      const k = expr.kind;
      if (
        k === SK.Identifier ||
        k === SK.PropertyAccessExpression ||
        k === SK.ElementAccessExpression ||
        k === SK.CallExpression ||
        k === SK.PrefixUnaryExpression ||
        k === SK.ParenthesizedExpression
      ) {
        return true;
      }
      if (k === SK.BinaryExpression) {
        const op = expr.operatorToken?.kind;
        return op !== SK.CommaToken && !isAssignmentOp(op);
      }
      return false;
    };
    const isSafeTernaryBranch = (expr: TsNode | undefined): boolean => {
      if (!expr) return false;
      return !(expr.kind === SK.BinaryExpression && expr.operatorToken?.kind === SK.CommaToken);
    };
    const visit6d = (node: TsNode): void => {
      if (
        node.kind === SK.IfStatement &&
        node.thenStatement?.kind === SK.ExpressionStatement &&
        node.elseStatement?.kind === SK.ExpressionStatement &&
        isSafeTernaryCond(node.expression) &&
        isSafeTernaryBranch(node.thenStatement.expression) &&
        isSafeTernaryBranch(node.elseStatement.expression)
      ) {
        const cExpr = node.expression!;
        const aExpr = node.thenStatement.expression!;
        const bExpr = node.elseStatement.expression!;
        const cStart = cExpr.getStart(sf);
        const cTxt = cur.slice(cStart, cExpr.getEnd()).trimStart();
        if (
          !cTxt.startsWith('{') &&
          !cTxt.startsWith('function') &&
          !cTxt.startsWith('class') &&
          !cTxt.startsWith('async') &&
          !cTxt.startsWith('let')
        ) {
          const ns = node.getStart(sf);
          const ne = node.getEnd();
          const aStart = aExpr.getStart(sf);
          const aEnd = aExpr.getEnd();
          const bStart = bExpr.getStart(sf);
          const bEnd = bExpr.getEnd();
          const repLen = (cExpr.getEnd() - cStart) + 1 + (aEnd - aStart) + 1 + (bEnd - bStart) + 1;
          if (repLen < ne - ns) {
            edits.push({ start: ns, end: cStart, text: '' });
            edits.push({ start: cExpr.getEnd(), end: aStart, text: '?' });
            edits.push({ start: aEnd, end: bStart, text: ':' });
            edits.push({ start: bEnd, end: ne, text: ';' });
            return;
          }
        }
      }
      ts.forEachChild(node, visit6d);
    };
    visit6d(sf);
    const next = spliceNonOverlapping(cur, edits);
    if (next === null) return src;
    cur = next;
  }

  // Micro-pass 6e: flip `!a ? b : c` -> `a ? c : b`, merge consecutive bare-jump
  // `if(a)return;if(b)return;` -> `if(a||b)return;`, and strip redundant parens.
  {
    const sf = ts.createSourceFile(fileName, cur, ts.ScriptTarget.Latest!, true, ts.ScriptKind.JS!);
    if (sf.parseDiagnostics && sf.parseDiagnostics.length > 0) return src;
    const edits: Array<{ start: number; end: number; text: string }> = [];

    const isBareJump = (s: TsNode | undefined, kind: number): boolean =>
      Boolean(s && s.kind === kind && !s.expression && !s.label);

    const visit6e = (node: TsNode): void => {
      const k = node.kind;
      if (
        (k === SK.FunctionDeclaration ||
          k === SK.FunctionExpression ||
          k === SK.ArrowFunction ||
          k === SK.MethodDeclaration ||
          k === SK.SetAccessor ||
          k === SK.Constructor) &&
        node.body?.kind === SK.Block &&
        node.body.statements &&
        node.body.statements.length > 0
      ) {
        const last = node.body.statements[node.body.statements.length - 1]!;
        if (isBareJump(last, SK.ReturnStatement)) {
          edits.push({ start: last.getStart(sf), end: last.getEnd(), text: '' });
        }
      }
      if (
        k === SK.ConditionalExpression &&
        node.condition &&
        node.whenTrue &&
        node.whenFalse
      ) {
        const isNotZero = (n: TsNode): boolean =>
          n.kind === SK.PrefixUnaryExpression &&
          n.operator === SK.ExclamationToken &&
          n.operand?.kind === SK.NumericLiteral &&
          n.operand.text === '0';
        const isNotOne = (n: TsNode): boolean =>
          n.kind === SK.PrefixUnaryExpression &&
          n.operator === SK.ExclamationToken &&
          n.operand?.kind === SK.NumericLiteral &&
          n.operand.text === '1';
        const ns = node.getStart(sf);
        const ne = node.getEnd();
        if (isNotZero(node.whenTrue) && isNotOne(node.whenFalse) && !needsUnaryParentParens(node)) {
          const cTxt = cur.slice(node.condition.getStart(sf), node.condition.getEnd());
          const rep = isSimpleUnaryOperand(node.condition) ? `!!${cTxt}` : `!!(${cTxt})`;
          if (rep.length < ne - ns) {
            edits.push({ start: ns, end: ne, text: rep });
            return;
          }
        }
        if (isNotOne(node.whenTrue) && isNotZero(node.whenFalse) && !needsUnaryParentParens(node)) {
          const cTxt = cur.slice(node.condition.getStart(sf), node.condition.getEnd());
          const rep = isSimpleUnaryOperand(node.condition) ? `!${cTxt}` : `!(${cTxt})`;
          if (rep.length < ne - ns) {
            edits.push({ start: ns, end: ne, text: rep });
            return;
          }
        }
      }
      if (
        k === SK.ConditionalExpression &&
        node.condition?.kind === SK.PrefixUnaryExpression &&
        node.condition.operator === SK.ExclamationToken &&
        node.condition.operand &&
        node.condition.operand.kind !== SK.PrefixUnaryExpression &&
        node.whenTrue &&
        node.whenFalse
      ) {
        const inner = node.condition.operand;
        const cTxt = cur.slice(inner.getStart(sf), inner.getEnd());
        const tTxt = cur.slice(node.whenTrue.getStart(sf), node.whenTrue.getEnd());
        const fTxt = cur.slice(node.whenFalse.getStart(sf), node.whenFalse.getEnd());
        const ns = node.getStart(sf);
        const ne = node.getEnd();
        const rawRep = `${cTxt}?${fTxt}:${tTxt}`;
        const prevCh = ns > 0 ? cur[ns - 1]! : '';
        const needSpace =
          (prevCh !== '' && /[A-Za-z0-9_$]/.test(prevCh) && /^[A-Za-z0-9_$]/.test(rawRep)) ||
          (prevCh === '/' && rawRep.startsWith('/'));
        const rep = needSpace ? ` ${rawRep}` : rawRep;
        if (rep.length < ne - ns) {
          edits.push({ start: ns, end: ne, text: rep });
          return;
        }
      }
      if (k === SK.Block && node.statements && node.statements.length >= 2) {
        const sts = node.statements;
        const skipped = new Set<TsNode>();
        let i = 0;
        while (i < sts.length) {
          const st = sts[i]!;
          if (
            st.kind === SK.IfStatement &&
            !st.elseStatement &&
            (isBareJump(st.thenStatement, SK.ReturnStatement) ||
              isBareJump(st.thenStatement, SK.ContinueStatement) ||
              isBareJump(st.thenStatement, SK.BreakStatement))
          ) {
            const jk = st.thenStatement!.kind;
            let j = i + 1;
            while (
              j < sts.length &&
              sts[j]!.kind === SK.IfStatement &&
              !sts[j]!.elseStatement &&
              isBareJump(sts[j]!.thenStatement, jk)
            ) {
              j += 1;
            }
            if (j - i >= 2) {
              const conds: string[] = [];
              for (let m = i; m < j; m += 1) {
                skipped.add(sts[m]!);
                const e = sts[m]!.expression!;
                const et = cur.slice(e.getStart(sf), e.getEnd());
                const op = e.kind === SK.BinaryExpression ? e.operatorToken?.kind : undefined;
                const needP =
                  e.kind === SK.ConditionalExpression ||
                  e.kind === SK.ArrowFunction ||
                  e.kind === SK.YieldExpression ||
                  op === SK.CommaToken ||
                  op === SK.QuestionQuestionToken ||
                  isAssignmentOp(op);
                conds.push(needP ? `(${et})` : et);
              }
              const kw =
                jk === SK.ReturnStatement
                  ? 'return'
                  : jk === SK.ContinueStatement
                    ? 'continue'
                    : 'break';
              const endPos = sts[j - 1]!.getEnd();
              const semi = cur[endPos - 1] === ';' ? ';' : '';
              edits.push({
                start: st.getStart(sf),
                end: endPos,
                text: `if(${conds.join('||')})${kw}${semi}`,
              });
              i = j;
              continue;
            }
          }
          i += 1;
        }
        for (const st of sts) {
          if (!skipped.has(st)) visit6e(st);
        }
        return;
      }
      if (k === SK.ParenthesizedExpression && node.expression && node.parent) {
        const p = node.parent;
        const inner = node.expression;
        const isComma =
          inner.kind === SK.BinaryExpression && inner.operatorToken?.kind === SK.CommaToken;
        const isObjOrFn =
          inner.kind === SK.ObjectLiteralExpression ||
          inner.kind === SK.FunctionExpression ||
          inner.kind === SK.ClassExpression;
        if (!isComma && !isObjOrFn) {
          const safeParent =
            (p.kind === SK.IfStatement && p.expression === node) ||
            (p.kind === SK.WhileStatement && p.expression === node) ||
            (p.kind === SK.DoStatement && p.expression === node) ||
            (p.kind === SK.SwitchStatement && p.expression === node) ||
            (p.kind === SK.ReturnStatement && p.expression === node) ||
            (p.kind === SK.ThrowStatement && p.expression === node) ||
            (p.kind === SK.VariableDeclaration && p.initializer === node) ||
            (p.kind === SK.CallExpression && Boolean(p.arguments?.includes(node))) ||
            p.kind === SK.ArrayLiteralExpression ||
            (p.kind === SK.PropertyAssignment && p.initializer === node) ||
            (p.kind === SK.ParenthesizedExpression && p.expression === node);
          if (safeParent) {
            const ps = node.getStart(sf);
            const pe = node.getEnd();
            const isRestricted = p.kind === SK.ReturnStatement || p.kind === SK.ThrowStatement;
            const hasRestrictedNl =
              isRestricted && /[\r\n\u2028\u2029]/.test(cur.slice(ps + 1, inner.getStart(sf)));
            if (cur[ps] === '(' && cur[pe - 1] === ')' && !hasRestrictedNl) {
              edits.push({ start: ps, end: ps + 1, text: isRestricted ? ' ' : '' });
              edits.push({ start: pe - 1, end: pe, text: '' });
            }
          }
        }
      }
      ts.forEachChild(node, visit6e);
    };
    visit6e(sf);
    const next = spliceNonOverlapping(cur, edits);
    if (next === null) return src;
    cur = next;
  }

  // Final fail-closed parse verification: if compaction ever produced invalid JS,
  // return the uncompacted mangled source intact.
  const verifySf = ts.createSourceFile(fileName, cur, ts.ScriptTarget.Latest!, false, ts.ScriptKind.JS!);
  if (verifySf.parseDiagnostics && verifySf.parseDiagnostics.length > 0) {
    return src;
  }
  return cur;
}

function collectMutableExportNames(ts: TsApi, src: string, fileName: string, out: Set<string>): void {
  if (!/\bexport(?:\s+(?:let|var)\b|\s*\{)/.test(src)) return;
  const SK = ts.SyntaxKind;
  const NF = ts.NodeFlags;
  const sf = ts.createSourceFile(fileName, src, ts.ScriptTarget.Latest!, true, ts.ScriptKind.JS!);
  const mutableLocals = new Set<string>();
  const addBindingIds = (node: TsNode | undefined, dest: Set<string>): void => {
    if (!node) return;
    if (node.kind === SK.Identifier && node.text) {
      dest.add(node.text);
    } else if (node.kind === SK.ObjectBindingPattern || node.kind === SK.ArrayBindingPattern) {
      ts.forEachChild(node, (el) => {
        if (el.kind === SK.BindingElement) addBindingIds(el.name, dest);
      });
    }
  };
  for (const st of sf.statements ?? []) {
    if (st.kind === SK.VariableStatement) {
      const isExp = Boolean(st.modifiers?.some((m) => m.kind === SK.ExportKeyword));
      ts.forEachChild(st, (ch) => {
        if (ch.kind !== SK.VariableDeclarationList || (ch.flags & NF.Const!) !== 0) return;
        ts.forEachChild(ch, (vd) => {
          if (vd.kind !== SK.VariableDeclaration) return;
          addBindingIds(vd.name, mutableLocals);
          if (isExp) addBindingIds(vd.name, out);
        });
      });
    }
  }
  if (mutableLocals.size === 0) return;
  for (const st of sf.statements ?? []) {
    if (st.kind === SK.ExportDeclaration && !st.moduleSpecifier) {
      ts.forEachChild(st, (nc) => {
        if (nc.kind !== SK.NamedExports) return;
        ts.forEachChild(nc, (sp) => {
          if (sp.kind !== SK.ExportSpecifier) return;
          const local = sp.propertyName?.text ?? sp.name?.text;
          const exported = sp.name?.text;
          if (local && exported && mutableLocals.has(local)) out.add(exported);
        });
      });
    }
  }
}

function mangleFileInPlace(
  ts: TsApi,
  filePath: string,
  label: string,
  preserveTwoLineBanner: boolean,
  pinnedImports: ReadonlySet<string>,
): { before: number; after: number; renamed: number; bailed: string | null } {
  const raw = readFileSync(filePath, 'utf8');
  let prefix = '';
  let body = raw;
  if (preserveTwoLineBanner) {
    const nl1 = raw.indexOf('\n');
    const nl2 = nl1 === -1 ? -1 : raw.indexOf('\n', nl1 + 1);
    if (nl2 !== -1 && raw.startsWith('//') && raw.startsWith('//', nl1 + 1)) {
      prefix = raw.slice(0, nl2 + 1);
      body = raw.slice(nl2 + 1);
    }
  }
  const res = mangleJs(ts, body, label, pinnedImports);
  if (res.bailedReason === null && res.code !== body) {
    writeFileSync(filePath, prefix + res.code, 'utf8');
  }
  return {
    before: body.length,
    after: res.code.length,
    renamed: res.renamedCount,
    bailed: res.bailedReason,
  };
}

function main(argv: readonly string[]): void {
  let tscPath = '';
  let manifestPath = '';
  let showStats = false;
  const files: string[] = [];
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg === '--tsc' && i + 1 < argv.length) {
      tscPath = argv[++i]!;
    } else if (arg === '--manifest' && i + 1 < argv.length) {
      manifestPath = argv[++i]!;
    } else if (arg === '--file' && i + 1 < argv.length) {
      files.push(argv[++i]!);
    } else if (arg === '--stats') {
      showStats = true;
    } else {
      throw new Error(`Unknown or incomplete argument: ${arg}`);
    }
  }
  const ts = loadTypeScript(tscPath);
  const jobs: Array<{ label: string; path: string; banner: boolean }> = [];
  if (manifestPath) {
    for (const line of readFileSync(manifestPath, 'utf8').split('\n')) {
      if (!line) continue;
      const tab = line.indexOf('\t');
      if (tab === -1) throw new Error(`Malformed manifest line: ${line}`);
      jobs.push({
        label: line.slice(0, tab),
        path: line.slice(tab + 1),
        banner: true,
      });
    }
  }
  for (const fp of files) {
    jobs.push({ label: fp, path: fp, banner: false });
  }
  const pinnedImports = new Set<string>();
  for (const job of jobs) {
    collectMutableExportNames(ts, readFileSync(job.path, 'utf8'), job.label, pinnedImports);
  }
  let totalBefore = 0;
  let totalAfter = 0;
  let totalRenamed = 0;
  let bailedCount = 0;
  for (const job of jobs) {
    const st = mangleFileInPlace(ts, job.path, job.label, job.banner, pinnedImports);
    totalBefore += st.before;
    totalAfter += st.after;
    totalRenamed += st.renamed;
    if (st.bailed !== null) {
      bailedCount += 1;
      process.stderr.write(`  ! mangle_js skipped ${job.label}: ${st.bailed}\n`);
    }
  }
  if (showStats) {
    process.stdout.write(
      `mangle_js: ${jobs.length} files, ${totalRenamed} bindings, ${totalBefore} -> ${totalAfter} chars, ${bailedCount} skipped\n`,
    );
  }
}

const entryArg = process.argv[1];
if (entryArg && existsSync(entryArg) && import.meta.url === pathToFileURL(realpathSync(entryArg)).href) {
  try {
    main(process.argv.slice(2));
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    process.stderr.write(`  ✗ mangle_js: ${msg}\n`);
    process.exit(1);
  }
}
