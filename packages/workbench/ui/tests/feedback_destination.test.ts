// Unit tests for Feedback dual-destination routing, GitHub issue URL construction,
// secret/cookie/JWT/local-path redaction, URL length bounds, and PNG clipboard copy.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { afterEach, describe, it } from 'node:test';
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

// Build synthetic home-directory fixtures dynamically so static leak scanners do not confuse them with real paths.
const fakePath = (...parts: string[]): string => `/${parts.join('/')}`;

function makeContext(overrides: Partial<import('../feedback.ts').FeedbackContextPayload> = {}): import('../feedback.ts').FeedbackContextPayload {
  return {
    url: 'https://alice:hunter2@app.example.test:7701/?view=settings&tab=general&token=tok_secret_123&api_key=ak_999&session=sess_1&sid=s_2&cookie=c_3&code=oauth_4&state=st_5&cap=cap_6#frag-secret',
    view: 'settings',
    thread_id: 'msg-private-thread-uuid-0001',
    focused_pane: 'settings',
    viewport: { width: 1440, height: 900, dpr: 2, mode: 'desktop' },
    theme: { id: 'terminal-one-dark', scheme: 'dark', contrast: 'normal', density: 0 },
    ui_version: '0.4.2-abc1234',
    sync: { phase: 'live', last_seq: 42, pending_count: 0 },
    recent_errors: [`private internal error at ${fakePath('home', 'alice', 'secret.ts')} with ghp_1234567890abcdef`],
    ...overrides,
  };
}

describe('feedback destination & repo normalization', () => {
  const g = globalThis as Record<string, unknown>;
  afterEach(() => {
    delete g['__impDirectStoreConfig'];
    delete g['__impBootPlugins'];
  });

  it('defaults to github + danielsuo/impromptu', () => {
    assert.equal(fb.DEFAULT_FEEDBACK_DESTINATION, 'github');
    assert.equal(fb.DEFAULT_FEEDBACK_GITHUB_REPO, 'danielsuo/impromptu');
    assert.deepEqual(fb.resolveFeedbackRoutingConfig(null), {
      defaultDestination: 'github',
      githubRepo: 'danielsuo/impromptu',
    });
  });

  it('validates destination tokens and strict owner/repo slugs', () => {
    assert.equal(fb.normalizeFeedbackDestination('github'), 'github');
    assert.equal(fb.normalizeFeedbackDestination('  IMPROMPTU  '), 'impromptu');
    for (const bad of ['', '   ', 'local', 'self-solve', 'github\n', 'github\0', 42, null, undefined]) {
      assert.equal(fb.normalizeFeedbackDestination(bad), undefined, `dest=${String(bad)}`);
    }

    assert.equal(fb.normalizeFeedbackGitHubRepo('  danielsuo/impromptu  '), 'danielsuo/impromptu');
    assert.equal(fb.normalizeFeedbackGitHubRepo('acme-org/my_repo.v2'), 'acme-org/my_repo.v2');
    assert.equal(fb.normalizeFeedbackGitHubRepo(`${'a'.repeat(39)}/${'r'.repeat(100)}`), `${'a'.repeat(39)}/${'r'.repeat(100)}`);
    for (const bad of [
      '',
      '   ',
      'impromptu',
      'a/',
      '/b',
      'a/b/c',
      'https://github.com/danielsuo/impromptu',
      'javascript:alert(1)/x',
      '../impromptu',
      'owner/..',
      'owner/.',
      'owner/a..b',
      'owner/repo.git',
      'owner/repo.GIT',
      'owner/repo?labels=x',
      'owner/repo#frag',
      'owner/repo\n',
      '-bad/repo',
      'bad-/repo',
      'bad--owner/repo',
      'bad_owner/repo',
      'owner/.hidden',
      'owner/has space',
      'owner@evil.example/repo',
      `${'a'.repeat(40)}/repo`,
      `owner/${'r'.repeat(101)}`,
    ]) {
      assert.equal(fb.normalizeFeedbackGitHubRepo(bad), undefined, `repo=${bad}`);
    }
  });

  it('resolves routing precedence: overrides > __impDirectStoreConfig > __impBootPlugins > #imp-mvp-plugins > defaults', () => {
    const fakeDoc = {
      defaultView: null,
      getElementById: (id: string) =>
        id === 'imp-mvp-plugins'
          ? {
              tagName: 'SCRIPT',
              textContent: JSON.stringify({
                feedback_default_destination: 'impromptu',
                feedback_github_repo: 'inline-org/repo',
              }),
            }
          : null,
    } as unknown as Document;

    assert.deepEqual(fb.resolveFeedbackRoutingConfig(fakeDoc), {
      defaultDestination: 'impromptu',
      githubRepo: 'inline-org/repo',
    });

    g['__impBootPlugins'] = {
      feedback_default_destination: 'github',
      feedback_github_repo: 'boot-org/repo',
    };
    assert.deepEqual(fb.resolveFeedbackRoutingConfig(fakeDoc), {
      defaultDestination: 'github',
      githubRepo: 'boot-org/repo',
    });

    g['__impDirectStoreConfig'] = {
      feedbackDefaultDestination: 'impromptu',
      feedbackGitHubRepo: 'https://evil.example/bad', // invalid -> falls through to boot-org/repo
    };
    assert.deepEqual(fb.resolveFeedbackRoutingConfig(fakeDoc), {
      defaultDestination: 'impromptu',
      githubRepo: 'boot-org/repo',
    });

    g['__impDirectStoreConfig'] = {
      feedbackDefaultDestination: 'impromptu',
      feedbackGitHubRepo: 'cfg-org/repo',
    };
    assert.deepEqual(
      fb.resolveFeedbackRoutingConfig(fakeDoc, { defaultDestination: 'github', githubRepo: 'opt-org/repo' }),
      { defaultDestination: 'github', githubRepo: 'opt-org/repo' },
    );
  });
});

describe('GitHub issue redaction & URL builder', () => {
  it('strips query secrets, origin, hash, cookies, JWTs, tokens, and local paths while keeping view/version/viewport', () => {
    const jwt = 'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c';
    const rawBody = [
      `Clicked save & saw error at ${fakePath('home', 'alice', 'projects', 'imp', 'app.ts')}:42`,
      `Also ${fakePath('usr', 'local', 'acme', 'home', 'bob', '.config', 'imp', 'config.toml')} and ${fakePath('Users', 'carol', 'Desktop', 'log.txt')}`,
      'Temp: /tmp/imp-run-99/out.log, ~/secrets/notes.md, file:///etc/passwd, C:\\Users\\dave\\AppData\\cfg.toml',
      'Keep public URL https://github.com/danielsuo/impromptu/issues and https://example.com/Users/docs',
      'Cookie: sid=alpha123; theme=dark; imp_sess=beta456',
      'Set-Cookie: auth=gamma789; HttpOnly; Secure',
      'Authorization: Bearer super_secret_bearer_token_99',
      `Tokens: sk-testsecret123456 ghp_abcdef1234567890 ${jwt}`,
      'Inline link: https://example.com/cb?code=abc999&session=xyz888&ok=1',
    ].join('\n');

    const issue = fb.buildGitHubFeedbackIssue({
      title: `Bug with ${fakePath('Users', 'alice', 'foo')} & token=leakme123 + 100% #1`,
      body: rawBody,
      context: makeContext(),
      imageCount: 1,
    });

    assert.equal(issue.repo, 'danielsuo/impromptu');
    assert.equal(issue.truncated, false);
    assert.ok(issue.url.startsWith('https://github.com/danielsuo/impromptu/issues/new?'));
    assert.ok(issue.url.length <= fb.MAX_GITHUB_ISSUE_URL_LEN);

    const parsed = new URL(issue.url);
    assert.equal(parsed.origin, 'https://github.com');
    assert.equal(parsed.pathname, '/danielsuo/impromptu/issues/new');
    assert.equal(parsed.searchParams.get('labels'), 'feedback');
    const title = parsed.searchParams.get('title') ?? '';
    const body = parsed.searchParams.get('body') ?? '';
    assert.equal(title, issue.title);
    assert.equal(body, issue.body);
    assert.ok(title.includes('100% #1'));

    for (const leaked of [
      'alice', 'bob', 'carol', 'dave', 'hunter2', 'app.example.test', 'frag-secret',
      'tok_secret_123', 'ak_999', 'sess_1', 's_2', 'c_3', 'oauth_4', 'st_5', 'cap_6',
      'alpha123', 'beta456', 'gamma789', 'super_secret_bearer_token_99',
      'sk-testsecret123456', 'ghp_abcdef1234567890', jwt, 'abc999', 'xyz888',
      'leakme123', 'imp-run-99', 'notes.md', '/etc/passwd',
      'msg-private-thread-uuid-0001', 'private internal error',
    ]) {
      assert.equal(issue.url.includes(leaked), false, `URL leaked ${leaked}`);
      assert.equal(body.includes(leaked), false, `body leaked ${leaked}`);
      assert.equal(title.includes(leaked), false, `title leaked ${leaked}`);
    }

    assert.ok(body.includes('https://github.com/danielsuo/impromptu/issues'));
    assert.ok(body.includes('https://example.com/Users/docs'));
    assert.ok(body.includes('### Screenshot'));
    assert.ok(body.includes('### Environment'));
    assert.ok(body.includes('- **Impromptu version:** `0.4.2-abc1234`'));
    assert.ok(body.includes('- **View:** `settings`'));
    assert.ok(body.includes('- **URL path:** `/?view=settings&tab=general`'));
    assert.ok(body.includes('- **Viewport:** `1440x900` (desktop, 2x)'));
    assert.ok(body.includes('- **Theme:** `terminal-one-dark` (`dark`)'));
  });

  it('sanitizes relative URLs, file: URLs, and local paths inside query values/pathnames', () => {
    assert.equal(
      fb.sanitizeGitHubFeedbackUrl(`/?view=chat&aside=1&sid=drop&token=drop&file=${fakePath('home', 'alice', 'x.txt')}`),
      '/?view=chat&aside=1&file=%5BREDACTED_PATH%5D',
    );
    assert.equal(
      fb.sanitizeGitHubFeedbackUrl('https://host.example.test/?view=chat&thread=msg-private-0001&thread_id=msg-private-0002&thread_mode=flat'),
      '/?view=chat&thread_mode=flat',
    );
    assert.equal(fb.sanitizeGitHubFeedbackUrl(`file://${fakePath('Users', 'alice', 'secret.html')}`), '[REDACTED_PATH]');
    assert.equal(fb.sanitizeGitHubFeedbackUrl(`${fakePath('home', 'alice', 'private')}?view=docs`), '[REDACTED_PATH]?view=docs');
    assert.equal(fb.sanitizeGitHubFeedbackUrl(''), '/');
  });

  it('omits Environment when context is null and falls back to default repo on invalid slug', () => {
    const issue = fb.buildGitHubFeedbackIssue({
      repo: 'https://evil.example/a/b',
      title: 'Minimal note',
      body: 'No context please.',
      context: null,
      imageCount: 0,
    });
    assert.equal(issue.repo, 'danielsuo/impromptu');
    assert.ok(issue.url.startsWith('https://github.com/danielsuo/impromptu/issues/new?'));
    assert.equal(issue.body, 'No context please.');
  });

  it('bounds URL length <= MAX_GITHUB_ISSUE_URL_LEN with multi-byte emoji and lone surrogates intact', () => {
    const hugeEmoji = '🚀🔥日本語 '.repeat(2_000) + '\uD800';
    const issue = fb.buildGitHubFeedbackIssue({
      title: '🧪'.repeat(400) + '\uDC00',
      body: hugeEmoji,
      context: makeContext({ url: `/?view=settings&q=${'🎉'.repeat(600)}` }),
      imageCount: 3,
    });
    assert.equal(issue.truncated, true);
    assert.ok(
      issue.url.length <= fb.MAX_GITHUB_ISSUE_URL_LEN,
      `expected <= ${fb.MAX_GITHUB_ISSUE_URL_LEN}, got ${issue.url.length}`,
    );
    // Must decode cleanly with zero broken percent-escapes or lone surrogates.
    const parsed = new URL(issue.url);
    assert.equal(parsed.searchParams.get('title'), issue.title);
    assert.equal(parsed.searchParams.get('body'), issue.body);
    assert.equal(parsed.searchParams.get('labels'), 'feedback');
    assert.doesNotThrow(() => decodeURIComponent(issue.url));

    // Moderate-size long body preserves Environment footer and notes truncation.
    const longAscii = fb.buildGitHubFeedbackIssue({
      title: 'Long report',
      body: 'step detail '.repeat(2_000),
      context: makeContext({ url: '/?view=settings' }),
      imageCount: 1,
    });
    assert.equal(longAscii.truncated, true);
    assert.ok(longAscii.url.length <= fb.MAX_GITHUB_ISSUE_URL_LEN);
    assert.ok(longAscii.body.includes('Truncated to fit GitHub URL limit'));
    assert.ok(longAscii.body.includes('- **Impromptu version:** `0.4.2-abc1234`'));
  });
});

describe('copyPngToClipboard', () => {
  it('copies PNG Blob and deferred Promise<Blob>, and falls back cleanly on errors/non-PNG/missing API', async () => {
    const written: Array<Record<string, Blob | PromiseLike<Blob>>> = [];
    class FakeItem {
      readonly items: Record<string, Blob | PromiseLike<Blob>>;
      constructor(items: Record<string, Blob | PromiseLike<Blob>>) {
        this.items = items;
      }
    }
    const deps = {
      clipboard: {
        write: async (items: ClipboardItem[]) => {
          written.push((items[0] as unknown as FakeItem).items);
        },
      },
      ClipboardItemCtor: FakeItem as unknown as NonNullable<import('../feedback.ts').PngClipboardDeps['ClipboardItemCtor']>,
    };

    const png = new Blob([new Uint8Array([137, 80, 78, 71])], { type: 'image/png' });
    assert.equal(await fb.copyPngToClipboard(png, deps), true);
    assert.equal(written.length, 1);
    assert.equal(written[0]?.['image/png'], png);

    // Deferred Promise<Blob> starts write synchronously before resolution.
    let resolveDeferred!: (b: Blob) => void;
    const deferred = new Promise<Blob>((r) => { resolveDeferred = r; });
    const pending = fb.copyPngToClipboard(deferred, deps);
    assert.equal(written.length, 2, 'clipboard.write must start synchronously inside user gesture');
    resolveDeferred(png);
    assert.equal(await pending, true);

    // Blob-only ClipboardItem constructor falls back to awaiting the Blob.
    class BlobOnlyItem {
      constructor(items: Record<string, Blob | PromiseLike<Blob>>) {
        if (!(items['image/png'] instanceof Blob)) throw new TypeError('Blob required');
      }
    }
    assert.equal(
      await fb.copyPngToClipboard(Promise.resolve(png), {
        clipboard: { write: async () => undefined },
        ClipboardItemCtor: BlobOnlyItem as unknown as NonNullable<import('../feedback.ts').PngClipboardDeps['ClipboardItemCtor']>,
      }),
      true,
    );

    // Non-PNG, rejected deferred promise (e.g. failed redact flatten), denied write, and missing API all return false.
    const jpg = new Blob([new Uint8Array([255, 216, 255])], { type: 'image/jpeg' });
    assert.equal(await fb.copyPngToClipboard(jpg, deps), false);
    assert.equal(await fb.copyPngToClipboard(Promise.resolve(jpg), deps), false);
    assert.equal(await fb.copyPngToClipboard(Promise.reject(new Error('flatten failed')), deps), false);
    assert.equal(
      await fb.copyPngToClipboard(png, {
        clipboard: { write: async () => { throw new Error('NotAllowedError'); } },
        ClipboardItemCtor: deps.ClipboardItemCtor,
      }),
      false,
    );
    assert.equal(
      await fb.copyPngToClipboard(Promise.reject(new Error('no api')), { clipboard: null, ClipboardItemCtor: undefined }),
      false,
    );
  });
});
