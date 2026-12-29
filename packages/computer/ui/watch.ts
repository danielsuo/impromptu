// Lazy Ring-2 `<imp-frame>` entry for `computer.watch` (`<= 960 B` gz, 0 cold `/` bytes).
import type { WatchFrameBridge } from './watch_app';

const g = globalThis as { document?: Document; impFrame?: WatchFrameBridge };
const d = g.document, f = g.impFrame;
if (d && f) {
  // Touch `f.ready` synchronously so bootstrap waits for `notifyReady()` after mount.
  const ready = f.ready;
  const href = new URL('../watch.css', import.meta.url).href;
  if (!d.querySelector(`link[href="${href}"]`)) {
    const l = d.createElement('link');
    l.rel = 'stylesheet';
    l.crossOrigin = 'anonymous';
    l.href = href;
    d.head.append(l);
  }
  void Promise.all([import('./watch_app'), ready]).then(
    ([m]) => m.bootWatch(d, f, import.meta.url),
    (e: unknown) => {
      f.reportError(e instanceof Error ? e.message : 'Failed to load Computer view');
    },
  );
}
