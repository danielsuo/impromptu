/**
 * Shared golden-fixture parity test locking `clients/web/core/key.ts` 1:1 with the Rust
 * shortcut validator in `packages/services/src/shortcuts.rs`
 * (`packages/services/tests/shortcuts_golden.json`).
 */

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  canonicalizeChord,
  compileWhen,
  validateBindings,
  whenMayOverlap,
} from '../core/dist/key.js';
import type { DoorClass } from '../core/doors.ts';
import type {
  ContextKey,
  ContextValue,
  KeyBinding,
  KeyConflictCode,
  KeyPlatform,
} from '../core/key.ts';

interface ExpectedConflict {
  readonly code: KeyConflictCode;
  readonly chord: string;
  readonly command: string | null;
  readonly existingCommand?: string | null;
  readonly platform?: KeyPlatform;
}

interface GoldenFixture {
  readonly schema_version: number;
  readonly canonicalize: readonly { readonly input: string; readonly expected: string | null }[];
  readonly expand: readonly { readonly chord: string; readonly mac: string; readonly other: string }[];
  readonly sacred_raw: readonly string[];
  readonly when_parse: readonly { readonly expr: string; readonly valid: boolean }[];
  readonly when_eval: readonly {
    readonly expr: string;
    readonly ctx: Readonly<Record<string, ContextValue>>;
    readonly expected: boolean;
  }[];
  readonly when_overlap: readonly { readonly a: string; readonly b: string; readonly expected: boolean }[];
  readonly validate_bindings: readonly {
    readonly name: string;
    readonly platforms?: readonly KeyPlatform[];
    readonly doors?: Readonly<Record<string, DoorClass>>;
    readonly bindings: readonly KeyBinding[];
    readonly expected: readonly ExpectedConflict[];
  }[];
}

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const FIXTURE_PATH = resolve(TEST_DIR, '../../../packages/services/tests/shortcuts_golden.json');
const golden = JSON.parse(readFileSync(FIXTURE_PATH, 'utf8')) as GoldenFixture;

describe('shortcuts shared golden fixture parity (clients/web/core/key.ts)', () => {
  it('matches canonicalizeChord for every fixture case and F1..F24', () => {
    assert.equal(golden.schema_version, 1);
    for (const row of golden.canonicalize) {
      assert.equal(
        canonicalizeChord(row.input),
        row.expected,
        `canonicalizeChord(${JSON.stringify(row.input)})`,
      );
    }
    for (let i = 1; i <= 24; i++) {
      assert.equal(canonicalizeChord(`f${i}`), `F${i}`);
      assert.equal(canonicalizeChord(`F${i}`), `F${i}`);
    }
  });

  it('matches mac/other platform expansion via duplicate-chord equivalence', () => {
    for (const row of golden.expand) {
      assert.equal(canonicalizeChord(row.mac), row.mac, `mac canonical: ${row.chord}`);
      assert.equal(canonicalizeChord(row.other), row.other, `other canonical: ${row.chord}`);
      assert.equal(row.mac.includes('Mod'), false, `mac expanded must omit Mod: ${row.mac}`);
      assert.equal(row.other.includes('Mod'), false, `other expanded must omit Mod: ${row.other}`);
      for (const [platform, target] of [
        ['mac', row.mac],
        ['other', row.other],
      ] as const) {
        const dup = validateBindings(
          [
            { chord: row.chord, command: 'a.one', layer: 'user' },
            { chord: target, command: 'a.two', layer: 'user' },
          ],
          { platforms: [platform] },
        );
        assert.equal(dup.length, 1, `${row.chord} vs ${target} on ${platform}`);
        assert.equal(dup[0]?.code, 'E_DUPLICATE_CHORD', `${row.chord} vs ${target} on ${platform}`);
      }
      if (row.mac !== row.other) {
        const crossMac = validateBindings(
          [
            { chord: row.chord, command: 'a.one', layer: 'user' },
            { chord: row.other, command: 'a.two', layer: 'user' },
          ],
          { platforms: ['mac'] },
        );
        assert.deepEqual(crossMac, [], `${row.chord} must not match ${row.other} on mac`);
        const crossOther = validateBindings(
          [
            { chord: row.chord, command: 'a.one', layer: 'user' },
            { chord: row.mac, command: 'a.two', layer: 'user' },
          ],
          { platforms: ['other'] },
        );
        assert.deepEqual(crossOther, [], `${row.chord} must not match ${row.mac} on other`);
      }
    }
  });

  it('rejects every SACRED_RAW chord on both mac and other', () => {
    for (const chord of golden.sacred_raw) {
      for (const platform of ['mac', 'other'] as const) {
        const res = validateBindings(
          [{ chord, command: 'a.cmd', layer: 'plugin' }],
          { platforms: [platform] },
        );
        assert.equal(res.length, 1, `sacred ${chord} on ${platform}`);
        assert.equal(res[0]?.code, 'E_SACRED_SHORTCUT', `sacred ${chord} on ${platform}`);
        assert.equal(res[0]?.platform, platform, `sacred ${chord} platform`);
      }
    }
  });

  it('matches WhenExpr parsing, evaluation, and overlap', () => {
    for (const row of golden.when_parse) {
      if (row.valid) {
        assert.doesNotThrow(() => compileWhen(row.expr), `expected valid: ${row.expr}`);
      } else {
        assert.throws(() => compileWhen(row.expr), `expected invalid: ${row.expr}`);
      }
    }
    for (const row of golden.when_eval) {
      const compiled = compileWhen(row.expr);
      const got = compiled.eval((k: ContextKey) =>
        Object.prototype.hasOwnProperty.call(row.ctx, k) ? row.ctx[k] : undefined,
      );
      assert.equal(got, row.expected, `eval(${JSON.stringify(row.expr)})`);
    }
    for (const row of golden.when_overlap) {
      assert.equal(
        whenMayOverlap(row.a, row.b),
        row.expected,
        `whenMayOverlap(${JSON.stringify(row.a)}, ${JSON.stringify(row.b)})`,
      );
    }
  });

  it('matches validateBindings conflict diagnostics', () => {
    for (const tc of golden.validate_bindings) {
      const doors = tc.doors;
      const got = validateBindings(tc.bindings, {
        ...(tc.platforms ? { platforms: tc.platforms } : {}),
        ...(doors ? { getDoor: (id: string) => doors[id] } : {}),
      }).map((c): ExpectedConflict => ({
        code: c.code,
        chord: c.chord,
        command: c.binding.command,
        ...(c.existing ? { existingCommand: c.existing.command } : {}),
        ...(c.platform ? { platform: c.platform } : {}),
      }));
      assert.deepEqual(got, tc.expected, `case ${tc.name}`);
    }
  });
});
