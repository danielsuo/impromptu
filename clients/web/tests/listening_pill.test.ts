// Unit tests for shared clients/web/components/listening_pill.ts (composing <imp-badge>).
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

registerHooks({
  resolve(specifier, context, nextResolve) {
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

const { createListeningPill, resolveListeningPill, syncListeningPill } = await import(
  '../components/listening_pill.ts'
);

class FakeBadge {
  readonly tagName: string;
  readonly attrs = new Map<string, string>();
  textContent = '';
  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
  }
  getAttribute(k: string): string | null {
    return this.attrs.get(k) ?? null;
  }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
  }
  hasAttribute(k: string): boolean {
    return this.attrs.has(k);
  }
}

describe('listening_pill', () => {
  it('distinguishes unknown null/NaN from verified zero and active counts', () => {
    const unknown = resolveListeningPill({ count: null });
    assert.equal(unknown.state, 'idle');
    assert.equal(unknown.tone, 'neutral');
    assert.equal(unknown.text, 'Listening · —');

    const nan = resolveListeningPill({ count: Number.NaN });
    assert.equal(nan.count, null);
    assert.equal(nan.text, 'Listening · —');

    const zero = resolveListeningPill({ count: 0 });
    assert.equal(zero.state, 'idle');
    assert.equal(zero.tone, 'neutral');
    assert.equal(zero.text, 'Listening · 0');
    assert.match(zero.ariaLabel, /0 active triggers/);

    const active = resolveListeningPill({ count: 7 });
    assert.equal(active.state, 'listening');
    assert.equal(active.tone, 'ok');
    assert.equal(active.text, 'Listening · 7');

    const one = resolveListeningPill({ count: 1, noun: 'listener' });
    assert.equal(one.ariaLabel, 'Listening to 1 active listener');

    const large = resolveListeningPill({ count: 1234 });
    assert.equal(large.state, 'listening');
    assert.equal(large.text, 'Listening · 1.2K');
  });

  it('handles partial pause, full pause, offline, and error precedence', () => {
    const partial = resolveListeningPill({ count: 4, pausedCount: 3 });
    assert.equal(partial.state, 'listening');
    assert.equal(partial.tone, 'ok');
    assert.equal(partial.text, 'Listening · 4/7');
    assert.match(partial.ariaLabel, /3 paused/);

    const allPausedByCount = resolveListeningPill({ count: 0, pausedCount: 5 });
    assert.equal(allPausedByCount.state, 'paused');
    assert.equal(allPausedByCount.tone, 'warn');
    assert.equal(allPausedByCount.text, 'Paused · 5');

    const pausedFlag = resolveListeningPill({ count: 2, paused: true });
    assert.equal(pausedFlag.state, 'paused');
    assert.equal(pausedFlag.tone, 'warn');
    assert.equal(pausedFlag.text, 'Paused · 2');

    const offline = resolveListeningPill({ count: 7, paused: true, offline: true });
    assert.equal(offline.state, 'offline');
    assert.equal(offline.tone, 'neutral');
    assert.equal(offline.text, 'Offline · 7');

    const err = resolveListeningPill({ count: null, offline: true, error: true });
    assert.equal(err.state, 'error');
    assert.equal(err.tone, 'danger');
    assert.equal(err.text, 'Degraded · —');
  });

  it('creates and syncs an <imp-badge> in place without paired CSS', () => {
    const here = dirname(fileURLToPath(import.meta.url));
    assert.equal(existsSync(resolve(here, '../components/listening_pill.css')), false);

    const fakeDoc = { createElement: (tag: string) => new FakeBadge(tag) } as unknown as Document;
    const pill = createListeningPill(fakeDoc, { count: 3, pausedCount: 1 });
    const fb = pill as unknown as FakeBadge;
    assert.equal(fb.tagName, 'IMP-BADGE');
    assert.equal(fb.hasAttribute('data-imp-listening-pill'), true);
    assert.equal(fb.getAttribute('data-listening-state'), 'listening');
    assert.equal(fb.getAttribute('data-listening-count'), '3');
    assert.equal(fb.getAttribute('data-paused-count'), '1');
    assert.equal(fb.getAttribute('tone'), 'ok');
    assert.equal(fb.getAttribute('variant'), 'soft');
    assert.equal(fb.getAttribute('size'), 'sm');
    assert.equal(fb.hasAttribute('dot'), true);
    assert.equal(fb.getAttribute('role'), 'status');
    assert.equal(fb.textContent, 'Listening · 3/4');

    syncListeningPill(pill, { count: null, offline: true, size: 'md' });
    assert.equal(fb.getAttribute('data-listening-state'), 'offline');
    assert.equal(fb.hasAttribute('data-listening-count'), false);
    assert.equal(fb.hasAttribute('data-paused-count'), false);
    assert.equal(fb.getAttribute('size'), 'md');
    assert.equal(fb.getAttribute('tone'), 'neutral');
    assert.equal(fb.textContent, 'Offline · —');
  });
});
