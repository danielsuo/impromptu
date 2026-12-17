const SW_VERSION = '__IMP_UI_VERSION__';
const CACHE_NAME = `impromptu-store-shell-${SW_VERSION}`;
const SHELL_ASSETS = [
  '/',
  '/tokens.css',
  '/manifest.webmanifest',
  '/icon.svg',
  '/icon-192.png',
  '/icon-512.png',
];

const sw = self as unknown as ServiceWorkerGlobalScope;

sw.addEventListener('install', (event: ExtendableEvent) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) =>
        Promise.allSettled(
          SHELL_ASSETS.map((u) => cache.add(new Request(u, { credentials: 'include' }))),
        ),
      )
      .then(() => sw.skipWaiting()),
  );
});

sw.addEventListener('activate', (event: ExtendableEvent) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((k) => k.startsWith('impromptu-store-shell-') && k !== CACHE_NAME)
            .map((k) => caches.delete(k)),
        ),
      )
      .then(() => sw.clients.claim()),
  );
});

sw.addEventListener('fetch', (event: FetchEvent) => {
  const req = event.request;
  if (req.method !== 'GET') return;
  const url = new URL(req.url);
  if (url.origin !== sw.location.origin) return;
  if (
    url.pathname.startsWith('/api/') ||
    url.pathname.startsWith('/tmux/') ||
    url.pathname === '/healthz' ||
    url.pathname === '/readyz' ||
    url.pathname === '/events' ||
    url.pathname === '/sse_mux_worker.js' ||
    url.pathname === '/widget_frame' ||
    url.pathname === '/widgets.js' ||
    url.pathname === '/components.js' ||
    url.pathname.startsWith('/components/') ||
    url.pathname.startsWith('/widgets/') ||
    url.pathname.startsWith('/sdk/') ||
    url.pathname.startsWith('/core/') ||
    url.pathname.startsWith('/presets/') ||
    url.pathname.startsWith('/themes/oop/') ||
    url.pathname.startsWith('/widgets/plugins/')
  ) {
    return;
  }

  const isCacheBust =
    url.searchParams.has('_r') || req.cache === 'reload' || req.cache === 'no-store';
  if (isCacheBust) {
    event.respondWith(fetch(url.href, { cache: 'no-store', credentials: 'include' }));
    return;
  }

  const isHtmlNav =
    req.mode === 'navigate' || url.pathname === '/' || url.pathname === '/index.html';
  const netReq = isHtmlNav
    ? fetch(url.href, { cache: 'no-store', credentials: 'include' })
    : fetch(req);

  event.respondWith(
    netReq
      .then((resp) => {
        const cc = resp?.headers?.get('cache-control')?.toLowerCase() ?? '';
        if (resp && resp.ok && !resp.redirected && resp.type === 'basic' && !cc.includes('no-store')) {
          const copy = resp.clone();
          caches
            .open(CACHE_NAME)
            .then((c) => c.put(req, copy))
            .catch(() => {});
        }
        return resp;
      })
      .catch(() =>
        caches.match(req).then((hit) => hit || caches.match('/')).then((r) => r || Response.error()),
      ),
  );
});
