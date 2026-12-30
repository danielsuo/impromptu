// Unit tests for feedback screenshot capture image sizing bounds (task-fw-3af257c34e2d8a6c).

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const fb = await import('../feedback.ts');

describe('computeCaptureImageSize', () => {
  it('downsamples large photos to rendered rect * scale while preserving natural aspect ratio', () => {
    // 3000x4000 photo in a 54x54 recent-files thumbnail at 2x capture scale (3:4 preserved).
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 54, 54, 2, 'cover'), { width: 108, height: 144 });
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 54, 54, 2, 'contain'), { width: 81, height: 108 });
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 54, 54, 2, 'scale-down'), { width: 81, height: 108 });
    // 3000x4000 photo in a 286x178 chat attachment thumbnail at 2x capture scale.
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 286, 178, 2, 'cover'), { width: 572, height: 763 });
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 286, 178, 2, 'fill'), { width: 572, height: 763 });
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 286, 178, 2, 'contain'), { width: 267, height: 356 });
  });

  it('never upscales, honors object-fit: none, and caps to MAX_CAPTURE_EDGE_PX without squashing', () => {
    assert.deepEqual(fb.computeCaptureImageSize(32, 24, 200, 200, 2, 'cover'), { width: 32, height: 24 });
    assert.deepEqual(fb.computeCaptureImageSize(400, 300, 50, 50, 2, 'none'), { width: 400, height: 300 });
    assert.deepEqual(
      fb.computeCaptureImageSize(3000, 4000, 50, 50, 2, 'none'),
      { width: 1920, height: fb.MAX_CAPTURE_EDGE_PX },
    );
    assert.deepEqual(
      fb.computeCaptureImageSize(3000, 4000, 2000, 2000, 2, 'cover'),
      { width: 1920, height: fb.MAX_CAPTURE_EDGE_PX },
    );
    assert.deepEqual(
      fb.computeCaptureImageSize(10_000, 10, 100, 100, 2, 'cover'),
      { width: fb.MAX_CAPTURE_EDGE_PX, height: 3 },
    );
    // Extreme aspect ratio still clamps the short edge to >= 1px.
    assert.deepEqual(
      fb.computeCaptureImageSize(10_000, 1, 100, 100, 1, 'contain'),
      { width: 100, height: 1 },
    );
  });

  it('rejects zero, negative, and non-finite dimensions and falls back to scale 1 on bad scale', () => {
    assert.equal(fb.computeCaptureImageSize(0, 100, 50, 50, 2, 'cover'), null);
    assert.equal(fb.computeCaptureImageSize(100, -1, 50, 50, 2, 'cover'), null);
    assert.equal(fb.computeCaptureImageSize(100, 100, 0, 50, 2, 'cover'), null);
    assert.equal(fb.computeCaptureImageSize(100, 100, 50, Number.NaN, 2, 'cover'), null);
    assert.equal(fb.computeCaptureImageSize(Number.POSITIVE_INFINITY, 100, 50, 50, 2, 'cover'), null);
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 54, 54, 0, 'cover'), { width: 54, height: 72 });
    assert.deepEqual(fb.computeCaptureImageSize(3000, 4000, 54, 54, Number.NaN, 'cover'), { width: 54, height: 72 });
  });
});
