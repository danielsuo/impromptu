/**
 * Deterministic unit & V8 execution-equivalence tests for `ui/scripts/mangle_js.ts`.
 * Covers scope/collision rules, TDZ, fail-closed bail-outs, shorthand/destructuring,
 * aliased exports, `isExportedFn` vs class fields, and `loadTypeScript` fallback.
 */

import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import {tmpdir} from 'node:os';
import {delimiter, dirname, join, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {loadTypeScript, mangleJs, type TsApi} from '../scripts/mangle_js.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
const SKIP_STACK_DIRS = new Set([
  'agents', 'core', 'imp', 'plugins', 'ui', 'eval', 'specs',
  'verifiers', 'scripts', 'docs', 'skills', 'target', 'node_modules',
]);

function findOnPath(bin: string): string {
  for (const dir of (process.env['PATH'] ?? '').split(delimiter)) {
    if (!dir) continue;
    const cand = join(dir, bin);
    if (existsSync(cand)) return cand;
  }
  return '';
}

function discoverTscPath(): string {
  const explicit = process.env['TSC_BIN']?.trim();
  if (explicit) {
    return explicit.includes('/') ? explicit : findOnPath(explicit);
  }
  const onPath = findOnPath('tsc');
  if (onPath) return onPath;
  for (const name of readdirSync(REPO_ROOT).sort()) {
    if (SKIP_STACK_DIRS.has(name) || name.startsWith('.')) continue;
    const sdir = join(REPO_ROOT, name);
    let st;
    try {
      st = lstatSync(sdir);
    } catch {
      continue;
    }
    if (!st.isDirectory() || st.isSymbolicLink()) continue;
    if (
      !existsSync(join(sdir, 'plugins')) &&
      !existsSync(join(sdir, 'verifiers', 'arch_ratchet.toml'))
    ) {
      continue;
    }
    const helper = join(sdir, 'deploy', 'frontend_toolchain.sh');
    if (!existsSync(helper) || lstatSync(helper).isSymbolicLink()) continue;
    const res = spawnSync('bash', [helper, '--root', REPO_ROOT], {
      encoding: 'utf8',
    });
    if (res.status !== 0) continue;
    for (const raw of res.stdout.split(/\r?\n/)) {
      if (raw.startsWith('TSC_BIN=/')) {
        const val = raw.slice('TSC_BIN='.length);
        if (existsSync(val)) return val;
      }
    }
  }
  return '';
}

const TSC_PATH = discoverTscPath();
let tsApi: TsApi | null = null;
try {
  tsApi = loadTypeScript(TSC_PATH);
} catch {
  tsApi = null;
}

let modSeq = 0;
async function importEsm(code: string): Promise<Record<string, unknown>> {
  const tagged = `${code}\n// #mangle-test-${++modSeq}\n`;
  const url = `data:text/javascript;base64,${Buffer.from(tagged, 'utf8').toString('base64')}`;
  return (await import(url)) as Record<string, unknown>;
}

async function assertEquivalent(
  ts: TsApi,
  src: string,
  opts: {readonly minRenamed?: number; readonly pinnedImports?: ReadonlySet<string>} = {},
): Promise<{readonly code: string; readonly orig: Record<string, unknown>; readonly mangled: Record<string, unknown>}> {
  const first = mangleJs(ts, src, 'case.js', opts.pinnedImports);
  const second = mangleJs(ts, src, 'case.js', opts.pinnedImports);
  assert.equal(first.bailedReason, null, `unexpected bail: ${first.bailedReason}`);
  assert.equal(first.code, second.code, 'mangleJs must be byte-deterministic');
  assert.ok(
    first.renamedCount >= (opts.minRenamed ?? 1),
    `expected >= ${opts.minRenamed ?? 1} renames, got ${first.renamedCount}:\n${first.code}`,
  );
  const [orig, mangled] = await Promise.all([importEsm(src), importEsm(first.code)]);
  assert.deepEqual(Object.keys(mangled).sort(), Object.keys(orig).sort(), 'export keys must match');
  if (typeof orig['run'] === 'function') {
    const expected = await (orig['run'] as () => unknown)();
    const actual = await (mangled['run'] as () => unknown)();
    assert.deepEqual(actual, expected, `runtime mismatch for:\n${first.code}`);
  }
  return {code: first.code, orig, mangled};
}

describe('ui/scripts/mangle_js.ts', () => {
  it('resolves loadTypeScript via symlinked tscPath, cwd fallback, and throws when missing', () => {
    const base = mkdtempSync(join(tmpdir(), 'imp-mangle-test-'));
    const prevCwd = process.cwd();
    try {
      if (TSC_PATH) {
        const binDir = join(base, 'bin');
        mkdirSync(binDir);
        const link = join(binDir, 'tsc');
        symlinkSync(TSC_PATH, link);
        const loaded = loadTypeScript(link);
        assert.equal(typeof loaded.createSourceFile, 'function');
      }

      const emptyDir = join(base, 'empty');
      mkdirSync(emptyDir);
      process.chdir(emptyDir);
      assert.throws(
        () => loadTypeScript(join(emptyDir, 'no-such-tsc')),
        /Unable to resolve TypeScript compiler library from --tsc/,
      );

      const fallbackDir = join(base, 'fallback');
      const stubPkg = join(fallbackDir, 'node_modules', 'typescript');
      mkdirSync(stubPkg, {recursive: true});
      writeFileSync(join(stubPkg, 'index.js'), 'module.exports = { marker: "cwd-stub" };\n');
      process.chdir(fallbackDir);
      const stub = loadTypeScript(join(fallbackDir, 'missing-tsc')) as unknown as {marker?: string};
      assert.equal(stub.marker, 'cwd-stub');
    } finally {
      process.chdir(prevCwd);
      rmSync(base, {recursive: true, force: true});
    }
  });

  describe('mangleJs semantics', {skip: tsApi === null ? 'TypeScript compiler unavailable' : false}, () => {
    const ts = (): TsApi => tsApi!;

    it('preserves param default scope, block shadowing, and var-hoist collisions', async () => {
      await assertEquivalent(ts(), `
        const outerVal = 10;
        function withDefaults(first = outerVal, reader = () => first + outerVal) {
          var hoisted = 1;
          {
            let first = 99;
            const outerVal = 200;
            var hoisted = hoisted + first + outerVal;
          }
          function inner(shadow) {
            var shadow = shadow + 5;
            return shadow + hoisted;
          }
          return [first, reader(), hoisted, inner(3)];
        }
        function hoistBeforeDecl(flag) {
          const before = laterVar;
          if (flag) {
            var laterVar = 42;
          }
          for (var loopIdx = 0; loopIdx < 3; loopIdx++) {
            let blockItem = loopIdx * 2;
            laterVar = (laterVar ?? 0) + blockItem;
          }
          return [before, laterVar, loopIdx];
        }
        export function run() {
          return [withDefaults(), withDefaults(7), hoistBeforeDecl(true), hoistBeforeDecl(false)];
        }
      `, {minRenamed: 8});
    });

    it('preserves catch-binding and shared switch-block lexical scopes without collisions', async () => {
      await assertEquivalent(ts(), `
        function testCatch(inputVal) {
          const errVal = 'outer';
          let captured = '';
          try {
            throw new Error(inputVal);
          } catch (errVal) {
            const innerNote = errVal.message + '!';
            captured = innerNote;
          }
          let destructured = '';
          try {
            throw { message: 'boom', code: 7 };
          } catch ({ message, code: errCode }) {
            destructured = message + ':' + errCode;
          }
          return [errVal, captured, destructured];
        }
        function testSwitch(branch) {
          const sharedOuter = 'top';
          let out = '';
          switch (branch) {
            case 1:
              const caseAlpha = 'a';
              out += caseAlpha;
            case 2:
              const caseBeta = sharedOuter + '-b';
              out += ':' + caseBeta;
              break;
            default: {
              const caseAlpha = 'scoped';
              out = caseAlpha + ':' + sharedOuter;
            }
          }
          return out;
        }
        export function run() {
          return [testCatch('hi'), testSwitch(1), testSwitch(2), testSwitch(3)];
        }
      `, {minRenamed: 8});
    });

    it('preserves TDZ ReferenceError instead of leaking outer bindings', async () => {
      await assertEquivalent(ts(), `
        function probe(fn) {
          try {
            return ['ok', fn()];
          } catch (err) {
            return [err.name];
          }
        }
        export function run() {
          const shadowTarget = 'outer';
          const blockTdz = probe(() => {
            const readEarly = shadowTarget;
            let shadowTarget = 'inner';
            return readEarly + shadowTarget;
          });
          const paramTdz = probe(() => {
            const fn = (first = second, second = 2) => first + second;
            return fn();
          });
          const switchTdz = probe(() => {
            switch (2) {
              case 1:
                let caseOnly = 123;
                return caseOnly;
              case 2:
                return caseOnly;
            }
            return 0;
          });
          return [shadowTarget, blockTdz, paramTdz, switchTdz];
        }
      `, {minRenamed: 5});
    });

    it('fails closed on direct eval, with statements, escaped identifiers, and parse errors', () => {
      const evalCall = 'ev' + 'al';
      const cases: ReadonlyArray<readonly [string, RegExp]> = [
        [`export function run(secret) { return ${evalCall}('secret'); }\n`, /^direct-eval$/],
        ['export function run(obj) { with (obj) { return alpha; } }\n', /^with-statement$/],
        ['export function run() { const \\u0061lpha = 1; return alpha; }\n', /^escaped-ident:/],
        ['export function run( { return 1; }\n', /^parse-diagnostics$/],
      ];
      for (const [src, reasonRe] of cases) {
        const res = mangleJs(ts(), src, 'bail.js');
        assert.match(res.bailedReason ?? '', reasonRe);
        assert.equal(res.renamedCount, 0);
        assert.equal(res.code, src);
      }
    });

    it('preserves object shorthand, destructuring defaults, assignment targets, and rest', async () => {
      await assertEquivalent(ts(), `
        export function run() {
          const alpha = 1;
          const beta = 2;
          const packed = { alpha, beta, nested: { gamma: 3, delta: 4 } };
          const { alpha: renamedAlpha, beta: b2 = 9, missing = alpha + beta, nested: { gamma, ...restObj } } = packed;
          let targetOne = 0;
          let targetTwo = 0;
          ({ targetOne, targetTwo = 55 } = { targetOne: 44 });
          const [headItem, , tailItem = 8, ...tailRest] = [10, 20, undefined, 30, 40];
          const rewrap = ({ alpha, gamma = 7 }) => ({ alpha, gamma });
          return {
            packed,
            renamedAlpha,
            b2,
            missing,
            gamma,
            restObj,
            targetOne,
            targetTwo,
            headItem,
            tailItem,
            tailRest,
            rewrapped: rewrap({ alpha: 99 }),
          };
        }
      `, {minRenamed: 10});
    });

    it('preserves public export names via aliased exports, live let exports, and pinnedImports', async () => {
      const {code, mangled} = await assertEquivalent(ts(), `
        export const exportedConst = 123;
        export let liveCounter = 0;
        const internalValue = 'hello';
        const alreadyAliased = 'world';
        export function bumpCounter(step) {
          liveCounter += step;
          return liveCounter;
        }
        export { internalValue, alreadyAliased as publicAlias };
        export default function defaultEntry(value) {
          return value * 2 + exportedConst;
        }
        export function run() {
          return [exportedConst, internalValue, alreadyAliased, bumpCounter(4), defaultEntry(5)];
        }
      `, {minRenamed: 4});
      assert.match(code, /\bas exportedConst\b/);
      assert.match(code, /\bas bumpCounter\b/);
      // Explicit ExportSpecifier locals stay pinned to keep re-export clauses untouched.
      assert.match(code, /\bexport \{ internalValue, alreadyAliased as publicAlias \}/);
      assert.equal(mangled['liveCounter'], 4);
      assert.equal((mangled['bumpCounter'] as (n: number) => number)(3), 7);
      assert.equal(mangled['liveCounter'], 7);

      const pinned = mangleJs(
        ts(),
        `import { keepMe, renameMe } from './dep.js';\nexport const out = () => keepMe(renameMe);\n`,
        'imp.js',
        new Set(['keepMe']),
      );
      assert.equal(pinned.bailedReason, null);
      assert.match(pinned.code, /\bkeepMe\b/);
      assert.doesNotMatch(pinned.code, /\bkeepMe as\b/);
      assert.match(pinned.code, /\brenameMe as [A-Za-z_$]/);
    });

    it('keeps class names/fields intact and keeps exported function locals disjoint from class fields and inner bindings', async () => {
      const {code} = await assertEquivalent(ts(), `
        const fieldKey = 'dyn';
        const initVal = 11;
        export class SampleWidget {
          e = 1;
          t = 2;
          n = 3;
          #secret = initVal;
          [fieldKey] = initVal * 2;
          static label = 'widget';
          read(offset) {
            return this.e + this.t + this.n + this.#secret + this[fieldKey] + offset;
          }
        }
        export function exportedHelper(firstArg, secondArg) {
          const localSum = firstArg + secondArg;
          return localSum + initVal;
        }
        export function run() {
          const inst = new SampleWidget();
          return [inst.constructor.name, SampleWidget.label, inst.e, inst.t, inst.n, inst.dyn, inst.read(4), exportedHelper(5, 6)];
        }
      `, {minRenamed: 5});
      assert.match(code, /\bexport class SampleWidget\b/);
      const aliasMatch = /\b([A-Za-z_$][A-Za-z0-9_$]*) as exportedHelper\b/.exec(code);
      assert.ok(aliasMatch, `expected aliased exportedHelper in:\n${code}`);
      const fnLocal = aliasMatch[1]!;
      assert.ok(!['e', 't', 'n', 'label'].includes(fnLocal), `exported fn local '${fnLocal}' collided with class field`);
      // Verify the exported function's local name is not shadowed as a parameter inside itself.
      const declMatch = new RegExp(`function ${fnLocal.replace('$', '\\$')}\\(([^)]*)\\)`).exec(code);
      assert.ok(declMatch, `expected function declaration for ${fnLocal}`);
      const params = declMatch[1]!.split(',').map((s) => s.trim());
      assert.ok(!params.includes(fnLocal), `exported fn local '${fnLocal}' shadowed by param`);
    });
  });
});
