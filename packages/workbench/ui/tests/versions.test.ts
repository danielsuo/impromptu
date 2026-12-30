// Unit tests for Settings Versions & Updates parsing, state projection,
// filtering, safe HTTPS URLs, HTTP API contract, and static hygiene.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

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
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const mod = await import('../versions.ts');
const { createImpClient } = await import('@imp/core/host/client');

describe('versions pure contracts', () => {
  it('1. validates safe release HTTPS URLs and rejects credentials, non-HTTPS, and internal hosts', () => {
    assert.equal(mod.safeReleaseUrl('https://releases.example.com/v1.2.0'), 'https://releases.example.com/v1.2.0');
    assert.equal(mod.safeReleaseUrl('http://releases.example.com/v1'), null);
    assert.equal(mod.safeReleaseUrl('javascript:alert(1)'), null);
    assert.equal(mod.safeReleaseUrl('https://user:pass@releases.example.com/v1'), null);
    assert.equal(mod.safeReleaseUrl('https://token@releases.example.com/v1'), null);
    assert.equal(mod.safeReleaseUrl('https://localhost/v1'), null);
    assert.equal(mod.safeReleaseUrl('https://127.0.0.1/v1'), null);
    assert.equal(mod.safeReleaseUrl('https://svc.internal/v1'), null);
    assert.equal(mod.safeReleaseUrl('https://releases.example.com/v 1'), null);
    assert.equal(mod.safeReleaseUrl(''), null);
    assert.equal(mod.safeReleaseUrl(null), null);
  });

  it('2. parses /api/version payloads fail-closed and isolates malformed or disabled plugin entries', () => {
    assert.equal(mod.parseVersionPayload(null), null);
    assert.equal(mod.parseVersionPayload('bad'), null);
    assert.equal(mod.parseVersionPayload({}), null);

    const parsed = mod.parseVersionPayload({
      build_id: '0.0.1-1111111111111111',
      server_version: '0.0.1',
      server_update: {
        configured: true,
        available: true,
        status: 'update_available',
        current_version: 'rev/100',
        available_version: 'rev/105',
        summary: 'Fixes cache race',
        channel: 'stable',
        can_check: true,
        can_apply: false,
      },
      ui_version: '2222222222222222',
      ui_build_id: '2222222222222222',
      asset_manifest_hash: '1111111111111111',
      read_only: false,
      plugins: [
        null,
        { name: '', version: '1.0.0' },
        {
          name: 'alpha',
          label: 'Alpha Notes',
          enabled: true,
          source: 'config',
          version: '1.0.0',
          available_version: '1.2.0',
          update_available: true,
          status: 'update_available',
          summary: 'Faster indexing',
          release_url: 'https://example.com/alpha/1.2.0',
          registered: true,
        },
        {
          name: 'beta',
          enabled: false,
          source: 'builtin',
          version: '0.4.0',
          available_version: '0.9.0',
          update_available: true,
          status: 'update_available',
          release_url: 'https://example.com/beta',
          registered: true,
        },
        {
          name: 'gamma',
          enabled: true,
          source: 'config',
          version: '2.0.0',
          available_version: '2.0.0',
          update_available: true,
          status: 'update_available',
          release_url: 'javascript:alert(1)',
          registered: true,
        },
        {
          name: 'delta',
          enabled: true,
          source: 'builtin',
          version: '0.1.0',
          status: 'bogus_status',
          registered: false,
        },
      ],
    });

    assert.ok(parsed);
    assert.equal(parsed.serverVersion, '0.0.1');
    assert.equal(parsed.serverUpdate?.status, 'update_available');
    assert.equal(parsed.serverUpdate?.availableVersion, 'rev/105');
    assert.equal(parsed.uiVersion, '2222222222222222');
    assert.equal(parsed.plugins.length, 4);
    assert.equal(parsed.plugins[0]?.updateAvailable, true);
    assert.equal(parsed.plugins[0]?.releaseUrl, 'https://example.com/alpha/1.2.0');
    // Disabled plugin never surfaces an active update or release link.
    assert.equal(parsed.plugins[1]?.enabled, false);
    assert.equal(parsed.plugins[1]?.updateAvailable, false);
    assert.equal(parsed.plugins[1]?.availableVersion, null);
    assert.equal(parsed.plugins[1]?.releaseUrl, null);
    // Identical installed/available collapses to up_to_date and unsafe URL is dropped.
    assert.equal(parsed.plugins[2]?.status, 'up_to_date');
    assert.equal(parsed.plugins[2]?.updateAvailable, false);
    assert.equal(parsed.plugins[2]?.releaseUrl, null);
    // Unknown status falls back cleanly to unconfigured.
    assert.equal(parsed.plugins[3]?.status, 'unconfigured');
    assert.equal(parsed.plugins[3]?.updateAvailable, false);
  });

  it('3. computes server, UI drift (live + staged SW/iOS), unconfigured, and offline projections honestly', () => {
    const snapAligned = mod.parseVersionPayload({
      server_version: '0.0.1',
      server_update: null,
      ui_version: 'aaaa1111bbbb2222',
      asset_manifest_hash: 'aaaa1111bbbb2222',
      plugins: [],
    });
    const uncfg = mod.computeVersionsView({
      snapshot: snapAligned,
      loadedUiVersion: 'aaaa1111bbbb2222',
      offline: false,
      loadError: false,
      readOnly: false,
      // Stale pre-upgrade SW shell cache must NOT trigger a fake update without updateAvailable.
      swReadyVersion: '0000111100002222',
    });
    assert.equal(uncfg.server.status, 'unconfigured');
    assert.equal(uncfg.server.badge, 'No checker');
    assert.equal(uncfg.server.tone, 'neutral');
    assert.equal(uncfg.ui.status, 'up_to_date');
    assert.equal(uncfg.ui.badge, 'Up to date');
    assert.equal(uncfg.ui.canReload, false);
    assert.equal(uncfg.totalUpdates, 0);

    // Live server UI drift.
    const drift = mod.computeVersionsView({
      snapshot: snapAligned,
      loadedUiVersion: '9999000099990000',
      offline: false,
      loadError: false,
      readOnly: false,
    });
    assert.equal(drift.ui.status, 'update_available');
    assert.equal(drift.ui.badge, 'Update available');
    assert.equal(drift.ui.subtitle, '9999000099990000 \u2192 aaaa1111bbbb2222');
    assert.equal(drift.ui.canReload, true);
    assert.equal(drift.ui.reloadEnabled, true);
    assert.equal(drift.totalUpdates, 1);

    // Stale cached snapshot from before a reload must not flash a fake downgrade update.
    const staleCached = mod.computeVersionsView({
      snapshot: snapAligned,
      snapshotLive: false,
      loadedUiVersion: '9999000099990000',
      offline: false,
      loadError: false,
      readOnly: false,
    });
    assert.equal(staleCached.ui.status, 'unknown');
    assert.equal(staleCached.ui.subtitle, '9999000099990000');
    assert.equal(staleCached.ui.canReload, false);

    // Offline gates Reload (including staged SW/iOS shells per offline-safe refresh contract).
    const offUnstaged = mod.computeVersionsView({
      snapshot: snapAligned,
      loadedUiVersion: '9999000099990000',
      offline: true,
      loadError: false,
      readOnly: false,
    });
    assert.equal(offUnstaged.server.badge, 'Offline');
    assert.equal(offUnstaged.server.subtitle, '0.0.1');
    assert.equal(offUnstaged.ui.canReload, true);
    assert.equal(offUnstaged.ui.staged, false);
    assert.equal(offUnstaged.ui.reloadEnabled, false);

    const offStaged = mod.computeVersionsView({
      snapshot: snapAligned,
      loadedUiVersion: 'aaaa1111bbbb2222',
      updateAvailable: 'cccc3333dddd4444',
      iosReadyVersion: 'cccc3333dddd4444',
      offline: true,
      loadError: false,
      readOnly: false,
    });
    assert.equal(offStaged.ui.status, 'update_available');
    assert.equal(offStaged.ui.subtitle, 'aaaa1111bbbb2222 \u2192 cccc3333dddd4444');
    assert.equal(offStaged.ui.staged, true);
    assert.equal(offStaged.ui.reloadEnabled, false);

    // Cold offline with no cached snapshot shows honest em-dash + Offline.
    const coldOff = mod.computeVersionsView({
      snapshot: null,
      loadedUiVersion: 'aaaa1111bbbb2222',
      offline: true,
      loadError: false,
      readOnly: false,
    });
    assert.equal(coldOff.server.subtitle, '\u2014');
    assert.equal(coldOff.server.badge, 'Offline');
    assert.equal(coldOff.ui.subtitle, 'aaaa1111bbbb2222');
    assert.equal(coldOff.ui.badge, 'Offline');
  });

  it('4. filters by modifiedOnly, section, and query and auto-expands matched collapsed plugins', () => {
    const snap = mod.parseVersionPayload({
      server_version: '0.0.1',
      server_update: {
        configured: true,
        available: false,
        status: 'up_to_date',
        available_version: null,
        channel: 'stable',
        can_check: true,
        can_apply: false,
      },
      ui_version: 'aaaa1111bbbb2222',
      plugins: [
        { name: 'alpha', enabled: true, source: 'config', version: '1.0.0', available_version: '1.1.0', update_available: true, status: 'update_available', registered: true },
        { name: 'zeta', label: 'Zeta Sync', enabled: true, source: 'builtin', version: '0.2.0', status: 'up_to_date', registered: true },
      ],
    });
    const view = mod.computeVersionsView({
      snapshot: snap,
      loadedUiVersion: 'aaaa1111bbbb2222',
      offline: false,
      loadError: false,
      readOnly: false,
    });

    assert.equal(mod.filterVersionsView(view, '', true, '').visible, false);
    assert.equal(mod.filterVersionsView(view, '', false, 'providers').visible, false);
    assert.equal(mod.filterVersionsView(view, '', false, 'appearance').visible, false);
    for (const sec of ['', 'versions', 'version', 'updates', 'about', 'general']) {
      const f = mod.filterVersionsView(view, '', false, sec);
      assert.equal(f.visible, true, sec);
      assert.equal(f.showServer, true, sec);
      assert.equal(f.showUi, true, sec);
      assert.equal(f.autoExpandPlugins, false, sec);
    }
    const plugOnly = mod.filterVersionsView(view, '', false, 'plugins');
    assert.equal(plugOnly.visible, true);
    assert.equal(plugOnly.showServer, false);
    assert.equal(plugOnly.showUi, false);
    assert.equal(plugOnly.updatedPlugins.length, 1);
    assert.equal(plugOnly.otherPlugins.length, 1);

    const byZeta = mod.filterVersionsView(view, 'zeta', false, '');
    assert.equal(byZeta.visible, true);
    assert.equal(byZeta.showServer, false);
    assert.equal(byZeta.showUi, false);
    assert.equal(byZeta.updatedPlugins.length, 0);
    assert.equal(byZeta.otherPlugins.length, 1);
    assert.equal(byZeta.autoExpandPlugins, true);

    const bySecPlugin = mod.filterVersionsView(view, '', false, 'plugins.zeta');
    assert.equal(bySecPlugin.visible, true);
    assert.equal(bySecPlugin.otherPlugins.length, 1);
    assert.equal(bySecPlugin.autoExpandPlugins, true);

    assert.equal(mod.filterVersionsView(view, 'no-such-xyz-999', false, '').visible, false);
  });

  it('5. sends no-store HTTP requests and stays lazy with clean static hygiene', async () => {
    const calls: Array<{ url: string; method: string; cache: string | undefined }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        calls.push({ url: String(input), method: init?.method ?? 'GET', cache: init?.cache });
        return new Response(JSON.stringify({ ok: true, ui_version: 'aaaa1111bbbb2222' }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    });
    const api = mod.createHttpVersionsApi(client);
    await api.getVersion();
    await api.checkUpdates?.();
    assert.deepEqual(calls, [
      { url: '/api/version', method: 'GET', cache: 'no-store' },
      { url: '/api/update/check', method: 'POST', cache: 'no-store' },
    ]);

    const src = readFileSync(resolve(WB_UI, 'versions.ts'), 'utf8');
    assert.equal(/#[0-9a-fA-F]{3,8}\b|\brgba?\s*\(|\bhsla?\s*\(/.test(src), false, 'zero raw colors');
    assert.equal(/!important|100vw/.test(src), false, 'zero !important or 100vw');
    assert.equal(/\.innerHTML\b|insertAdjacentHTML|document\.write/.test(src), false, 'zero unsafe HTML sinks');
    assert.equal(/\.imp-wb-ver\[hidden\]|\.imp-wb-ver \[hidden\]/.test(src), false, 'redundant [hidden] rules pruned');
    assert.equal(/@media\s*\(\s*max-width\s*:\s*767px\s*\)/.test(src), false, '767px seam harmonized to 767.98px');
    assert.match(src, /@media\s*\(\s*max-width\s*:\s*767\.98px\s*\)/, 'harmonized 767.98px breakpoint');
    assert.match(src, /@container\s*\(\s*max-inline-size\s*:\s*40rem\s*\)/, 'split-pane container query present');
    assert.match(src, /disc\.sticky\s*=\s*true/, 'sticky plugin disclosure preserved');
    for (const file of ['dist/settings.js', 'dist/shell.js', 'dist/index.js', 'dist/boot.js']) {
      const dist = readFileSync(resolve(WB_UI, file), 'utf8');
      assert.equal(/^(?:import|export)\s+.*['"]\.\/versions(?:\.js)?['"]/m.test(dist), false, `${file} must not statically import versions.js`);
    }
  });
});
