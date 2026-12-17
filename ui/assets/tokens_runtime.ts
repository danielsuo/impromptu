(() => {
  type ThemeMode = 'system' | 'light' | 'dark';
  type ResolvedTheme = 'light' | 'dark';
  type DensityMode = 'compact' | 'default' | 'comfortable';

  interface ImpTokensHost {
    fmtNumber?: (value: unknown, opts?: Intl.NumberFormatOptions) => string;
    fmtCompact?: (value: unknown) => string;
    fmtPct?: (value: unknown, digits?: number) => string;
    fmtDateTime?: (
      value: number | string | Date | null | undefined,
      opts?: Intl.DateTimeFormatOptions,
    ) => string;
    fmtRelTime?: (ms: number | null | undefined, nowMs?: number) => string;
    relTime?: (ms: number | null | undefined) => string;
    setTheme?: (mode: ThemeMode) => ResolvedTheme;
    getTheme?: () => ThemeMode;
    resolvedTheme?: () => ResolvedTheme;
    cycleTheme?: () => ThemeMode;
    theme?: {
      get: () => ThemeMode;
      set: (mode: ThemeMode) => ResolvedTheme;
      resolved: () => ResolvedTheme;
      cycle: () => ThemeMode;
      getDensity: () => DensityMode;
      setDensity: (density: DensityMode) => DensityMode;
      getPlugin: () => string;
      setPlugin: (id: string | null, href?: string | null) => string;
      subscribe: (cb: (info: { theme: ThemeMode; resolvedTheme: ResolvedTheme; density: DensityMode }) => void) => () => void;
    };
  }

  const STORAGE_KEY = 'imp_theme';
  const DENSITY_KEY = 'imp_density';
  const PLUGIN_KEY = 'imp_theme_plugin';
  const TOKENS_LINK_ID = 'imp-tokens-css';
  const PLUGIN_LINK_ID = 'imp-theme-css';
  const LIGHT_BG_HEX = '#f3f5f8';
  const DARK_BG_HEX = '#0c1219';

  const TOKEN_KEYS = (
    '--bg --surface --soft --bd --fg --muted --accent --accent-fg --ok --working --warn --waiting --bad --err --info ' +
    '--chart-threshold --chart-overload-band --chart-breach-warn --chart-breach-bad ' +
    '--imp-chart-1 --imp-chart-2 --imp-chart-3 --imp-chart-4 --imp-chart-5 --imp-chart-6 --imp-chart-7 --imp-chart-8 ' +
    '--imp-surface-canvas --imp-surface-low --imp-surface-base --imp-surface-high --imp-surface-highest ' +
    '--imp-surface-container-lowest --imp-surface-container-low --imp-surface-container --imp-surface-container-high --imp-surface-container-highest ' +
    '--imp-accent-container --imp-on-accent-container --imp-ok-container --imp-on-ok-container --imp-warn-container --imp-on-warn-container ' +
    '--imp-bad-container --imp-on-bad-container --imp-info-container --imp-on-info-container --imp-scrim ' +
    '--imp-outline --imp-outline-variant --imp-hairline --imp-hairline-strong --imp-state-hover --imp-state-press --imp-state-selected --imp-ring-active ' +
    '--shadow-border --shadow-pane --shadow-pane-active --shadow-float --imp-font-sans --imp-font-mono ' +
    '--imp-fs-2xs --imp-fs-xs --imp-fs-sm --imp-fs-base --imp-fs-md --imp-fs-lg --imp-fs-xl --imp-measure --imp-bottom-chrome-h ' +
    '--imp-density --imp-row-pad --imp-gap ' +
    '--imp-z-base --imp-z-sticky --imp-z-dock --imp-z-popover --imp-z-modal --imp-z-toast --imp-z-tooltip --imp-z-feedback --imp-z-feedback-toast ' +
    '--imp-radius-xs --imp-radius-sm --imp-radius-md --imp-radius-lg --imp-radius-xl --imp-radius-pill ' +
    '--imp-dur-instant --imp-dur-fast --imp-dur-normal --imp-dur-slow --imp-dur-enter --imp-dur-exit --imp-dur-spring ' +
    '--imp-ease-out --imp-ease-drawer --imp-spring-linear --imp-spring-settled --imp-touch-min ' +
    '--imp-space-1 --imp-space-2 --imp-space-3 --imp-space-4 --imp-space-5 --imp-space-6 --surface-1 --surface-2 --surface-3 --surface2 --panel2'
  ).split(' ');

  function ensureTokensStylesheet(): void {
    if (document.getElementById(TOKENS_LINK_ID)) return;
    const head = document.head || document.documentElement;
    if (!head) return;
    const link = document.createElement('link');
    link.id = TOKENS_LINK_ID;
    link.rel = 'stylesheet';
    link.href = '/tokens.css';
    head.appendChild(link);
  }

  // --- Canonical Intl.* Formatting Helpers ---
  const numFmtCache = new Map<string, Intl.NumberFormat>();
  const dtFmtCache = new Map<string, Intl.DateTimeFormat>();

  function getNumFormatter(opts?: Intl.NumberFormatOptions): Intl.NumberFormat | null {
    if (typeof Intl === 'undefined' || typeof Intl.NumberFormat !== 'function') return null;
    const key = opts ? JSON.stringify(opts) : '';
    let fmt = numFmtCache.get(key);
    if (!fmt) {
      fmt = new Intl.NumberFormat(undefined, opts);
      numFmtCache.set(key, fmt);
    }
    return fmt;
  }

  function getDtFormatter(opts?: Intl.DateTimeFormatOptions): Intl.DateTimeFormat | null {
    if (typeof Intl === 'undefined' || typeof Intl.DateTimeFormat !== 'function') return null;
    const resolvedOpts: Intl.DateTimeFormatOptions = opts || { dateStyle: 'medium', timeStyle: 'short' };
    const key = JSON.stringify(resolvedOpts);
    let fmt = dtFmtCache.get(key);
    if (!fmt) {
      fmt = new Intl.DateTimeFormat(undefined, resolvedOpts);
      dtFmtCache.set(key, fmt);
    }
    return fmt;
  }

  const rtf = (() => {
    try {
      if (typeof Intl !== 'undefined' && typeof Intl.RelativeTimeFormat === 'function') {
        return new Intl.RelativeTimeFormat(undefined, { numeric: 'auto', style: 'narrow' });
      }
    } catch {
      // Ignore unsupported Intl.RelativeTimeFormat environments.
    }
    return null;
  })();

  function fmtNumber(value: unknown, opts?: Intl.NumberFormatOptions): string {
    const n = typeof value === 'number' ? value : Number(value);
    if (value === null || value === undefined || value === '' || !Number.isFinite(n)) return '—';
    const fmt = getNumFormatter(opts);
    return fmt ? fmt.format(n) : String(n);
  }

  function fmtCompact(value: unknown): string {
    return fmtNumber(value, { notation: 'compact', maximumFractionDigits: 1 });
  }

  function fmtPct(value: unknown, digits = 1): string {
    const n = typeof value === 'number' ? value : Number(value);
    if (value === null || value === undefined || value === '' || !Number.isFinite(n)) return '—';
    return fmtNumber(n / 100, { style: 'percent', maximumFractionDigits: digits });
  }

  function fmtDateTime(
    value: number | string | Date | null | undefined,
    opts?: Intl.DateTimeFormatOptions,
  ): string {
    if (value === null || value === undefined || value === '') return '—';
    const dt = value instanceof Date ? value : new Date(value);
    if (Number.isNaN(dt.getTime())) return '—';
    const fmt = getDtFormatter(opts);
    return fmt ? fmt.format(dt) : dt.toISOString();
  }

  const REL_UNITS: Array<[number, Intl.RelativeTimeFormatUnit, string]> = [
    [60, 'second', 's'], [3600, 'minute', 'm'], [86400, 'hour', 'h'],
    [2592000, 'day', 'd'], [31104000, 'month', 'mo'],
  ];

  function fmtRelTime(ms: number | null | undefined, nowMs = Date.now()): string {
    if (!ms || !Number.isFinite(Number(ms))) return 'never';
    const diffSec = Math.round((Number(ms) - nowMs) / 1000);
    const absSec = Math.abs(diffSec);
    if (absSec < 5) return rtf ? rtf.format(0, 'second') : 'now';
    let div = 1;
    for (const [lim, unit, suf] of REL_UNITS) {
      if (absSec < lim) {
        const v = Math.round(diffSec / div);
        return rtf ? rtf.format(v, unit) : `${Math.abs(v)}${suf} ago`;
      }
      div = lim;
    }
    const yrs = Math.round(diffSec / 31536000);
    return rtf ? rtf.format(yrs, 'year') : `${Math.abs(yrs)}y ago`;
  }

  // --- Theme State & /widget_frame PostMessage Synchronization ---
  const darkMql =
    typeof window.matchMedia === 'function' ? window.matchMedia('(prefers-color-scheme: dark)') : null;
  const themeListeners = new Set<(info: { theme: ThemeMode; resolvedTheme: ResolvedTheme; density: DensityMode }) => void>();

  function normalizeMode(raw: unknown): ThemeMode {
    return raw === 'light' || raw === 'dark' ? raw : 'system';
  }

  function normalizeDensity(raw: unknown): DensityMode {
    return raw === 'compact' || raw === 'comfortable' ? raw : 'default';
  }

  function getDensity(): DensityMode {
    const attr = document.documentElement.getAttribute('data-density');
    if (attr === 'compact' || attr === 'comfortable') return attr;
    try {
      return normalizeDensity(window.localStorage.getItem(DENSITY_KEY));
    } catch {
      return 'default';
    }
  }

  function getTheme(): ThemeMode {
    const attr = document.documentElement.getAttribute('data-theme');
    if (attr === 'light' || attr === 'dark') return attr;
    try {
      return normalizeMode(window.localStorage.getItem(STORAGE_KEY));
    } catch {
      return 'system';
    }
  }

  function resolvedTheme(): ResolvedTheme {
    const attr = document.documentElement.getAttribute('data-theme');
    if (attr === 'light' || attr === 'dark') return attr;
    const stored = getTheme();
    if (stored === 'light' || stored === 'dark') return stored;
    return darkMql?.matches ? 'dark' : 'light';
  }

  function syncThemeColorMeta(mode: ThemeMode, resolved: ResolvedTheme): void {
    const lm = document.getElementById('theme-color-meta') as HTMLMetaElement | null;
    const dm = document.getElementById('theme-color-meta-dark') as HTMLMetaElement | null;
    if (mode === 'system') {
      if (lm) { lm.content = LIGHT_BG_HEX; lm.setAttribute('media', '(prefers-color-scheme: light)'); }
      if (dm) { dm.content = DARK_BG_HEX; dm.setAttribute('media', '(prefers-color-scheme: dark)'); }
      return;
    }
    const hex = resolved === 'dark' ? DARK_BG_HEX : LIGHT_BG_HEX;
    if (lm) { lm.content = hex; lm.removeAttribute('media'); }
    if (dm) { dm.content = hex; dm.setAttribute('media', mode === 'dark' ? 'all' : 'not all'); }
  }

  function readResolvedTokens(): Record<string, string> {
    const cs = getComputedStyle(document.documentElement);
    const out: Record<string, string> = {};
    for (const k of TOKEN_KEYS) {
      const v = cs.getPropertyValue(k).trim();
      if (v) out[k] = v;
    }
    return out;
  }

  function buildThemePayload(): {
    type: 'widget.theme';
    theme: ThemeMode;
    resolvedTheme: ResolvedTheme;
    dataTheme: string | null;
    density: DensityMode;
    tokens: Record<string, string>;
  } {
    return {
      type: 'widget.theme',
      theme: getTheme(),
      resolvedTheme: resolvedTheme(),
      dataTheme: document.documentElement.getAttribute('data-theme'),
      density: getDensity(),
      tokens: readResolvedTokens(),
    };
  }

  function broadcastThemeToFrames(): void {
    const payload = buildThemePayload();
    for (const frame of document.querySelectorAll<HTMLIFrameElement>('iframe.imp-sandbox-frame')) {
      try { frame.contentWindow?.postMessage(payload, '*'); } catch {}
    }
  }

  function makeThemeIconSvg(resolved: ResolvedTheme): SVGSVGElement {
    const ns = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(ns, 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    const add = (tag: string, attrs: Record<string, string>) => {
      const el = document.createElementNS(ns, tag);
      for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      svg.appendChild(el);
    };
    const s = { fill: 'none', stroke: 'currentColor', 'stroke-width': '2', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' };
    if (resolved === 'dark') {
      add('circle', { cx: '12', cy: '12', r: '4', ...s });
      add('path', { d: 'M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41', ...s });
    } else {
      add('path', { d: 'M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z', ...s });
    }
    return svg;
  }

  function updateThemeToggleButtons(animate = false): void {
    const mode = getTheme();
    const res = resolvedTheme();
    const nextLabel = res === 'dark' ? 'Switch to light mode' : 'Switch to dark mode';
    const motion = animate ? (window.IMP_COMPONENTS?.motion || window.IMP?.ui?.()?.motion) : undefined;
    const buttons = document.querySelectorAll<HTMLButtonElement>('[data-widget="theme-toggle"]');
    for (const btn of buttons) {
      btn.setAttribute('aria-label', nextLabel);
      btn.setAttribute('aria-pressed', res === 'dark' ? 'true' : 'false');
      btn.title = `${res === 'dark' ? 'Dark' : 'Light'} mode (${nextLabel})`;
      btn.dataset.themeMode = mode;
      btn.dataset.resolvedTheme = res;
      if (btn.dataset.iconResolved !== res || !btn.querySelector('svg')) {
        const hadIcon = Boolean(btn.dataset.iconResolved);
        btn.dataset.iconResolved = res;
        const svg = makeThemeIconSvg(res);
        btn.replaceChildren(svg);
        if (hadIcon) motion?.animateIconAction(svg, 'icon-swap');
      }
    }
  }

  let lastThemeKey = '';
  let activePluginTheme = 'default';

  const PLUGIN_HREF_RE = /^\/themes\/oop\/[A-Za-z0-9_-]+\/[A-Za-z0-9_-]+\.css$/;

  const getPluginTheme = (): string => activePluginTheme;

  function setPluginTheme(id: string | null, href?: string | null): string {
    const cid = (id || '').trim();
    const ok = typeof href === 'string' && PLUGIN_HREF_RE.test(href) ? href : '';
    const prev = document.getElementById(PLUGIN_LINK_ID) as HTMLLinkElement | null;
    if (!cid || cid === 'default' || !ok) {
      prev?.remove();
      activePluginTheme = 'default';
      document.documentElement.removeAttribute('data-theme-plugin');
      try { localStorage.removeItem(PLUGIN_KEY); } catch {}
      return notifyThemeChange(true), activePluginTheme;
    }
    activePluginTheme = cid;
    document.documentElement.setAttribute('data-theme-plugin', cid);
    try { localStorage.setItem(PLUGIN_KEY, JSON.stringify({ id: cid, href: ok })); } catch {}
    const link = prev || Object.assign(document.createElement('link'), { id: PLUGIN_LINK_ID, rel: 'stylesheet' });
    if (!prev) {
      const tok = document.getElementById(TOKENS_LINK_ID);
      if (tok?.parentNode) tok.parentNode.insertBefore(link, tok.nextSibling);
      else document.head?.appendChild(link);
    }
    link.onload = () => notifyThemeChange(true);
    if (link.getAttribute('href') !== ok) link.href = ok;
    return notifyThemeChange(true), activePluginTheme;
  }

  function reconcilePluginTheme(): void {
    if (typeof fetch !== 'function') return;
    void fetch('/api/themes', { credentials: 'same-origin', cache: 'no-store' })
      .then((r) => (r.ok ? (r.json() as Promise<{ active_theme?: string; themes?: Array<{ id?: string; href?: string | null }> }>) : null))
      .then((d) => {
        if (!d || !Array.isArray(d.themes)) return;
        const cur = activePluginTheme;
        const target = cur !== 'default' ? cur : (typeof d.active_theme === 'string' ? d.active_theme.trim() : '');
        if (!target || target === 'default') return;
        const hit = d.themes.find((t) => t.id === target && t.href);
        if (hit?.href) setPluginTheme(target, hit.href);
        else if (cur !== 'default') setPluginTheme(null, null);
      })
      .catch(() => {});
  }

  function notifyThemeChange(force = false): void {
    const mode = getTheme();
    const res = resolvedTheme();
    const dens = getDensity();
    const attr = document.documentElement.getAttribute('data-theme') || '';
    const key = `${mode}:${res}:${attr}:${dens}:${activePluginTheme}`;
    if (!force && key === lastThemeKey) return;
    const isSwitch = Boolean(lastThemeKey);
    lastThemeKey = key;
    syncThemeColorMeta(mode, res);
    updateThemeToggleButtons(isSwitch);
    broadcastThemeToFrames();
    for (const cb of themeListeners) {
      try { cb({ theme: mode, resolvedTheme: res, density: dens }); } catch {}
    }
  }

  function setDensity(density: DensityMode): DensityMode {
    const next = normalizeDensity(density);
    try {
      if (next === 'default') {
        window.localStorage.removeItem(DENSITY_KEY);
      } else {
        window.localStorage.setItem(DENSITY_KEY, next);
      }
    } catch {
      // Ignore storage failures in private browsing.
    }
    if (next === 'compact' || next === 'comfortable') {
      document.documentElement.setAttribute('data-density', next);
    } else {
      document.documentElement.removeAttribute('data-density');
    }
    notifyThemeChange();
    return getDensity();
  }

  let themeSwitchRaf = 0;

  function withInstantThemeSwap(fn: () => void): void {
    const root = document.documentElement;
    if (root) root.setAttribute('data-theme-switching', '1');
    try {
      fn();
    } finally {
      if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') {
        if (themeSwitchRaf) window.cancelAnimationFrame(themeSwitchRaf);
        themeSwitchRaf = window.requestAnimationFrame(() => {
          themeSwitchRaf = window.requestAnimationFrame(() => {
            themeSwitchRaf = 0;
            root?.removeAttribute('data-theme-switching');
          });
        });
      } else {
        root?.removeAttribute('data-theme-switching');
      }
    }
  }

  function setTheme(mode: ThemeMode): ResolvedTheme {
    const next = normalizeMode(mode);
    try {
      if (next === 'system') {
        window.localStorage.removeItem(STORAGE_KEY);
      } else {
        window.localStorage.setItem(STORAGE_KEY, next);
      }
    } catch {
      // Ignore storage failures in private browsing.
    }
    withInstantThemeSwap(() => {
      if (next === 'light' || next === 'dark') {
        document.documentElement.setAttribute('data-theme', next);
      } else {
        document.documentElement.removeAttribute('data-theme');
      }
      notifyThemeChange();
    });
    return resolvedTheme();
  }

  function cycleTheme(): ThemeMode {
    const cur = getTheme();
    const next: ThemeMode = cur === 'system' ? 'light' : cur === 'light' ? 'dark' : 'system';
    setTheme(next);
    return next;
  }

  function initThemeSync(): void {
    ensureTokensStylesheet();
    try {
      const stored = window.localStorage.getItem(STORAGE_KEY);
      if (stored === 'light' || stored === 'dark') {
        document.documentElement.setAttribute('data-theme', stored);
      }
      const storedDensity = window.localStorage.getItem(DENSITY_KEY);
      if (storedDensity === 'compact' || storedDensity === 'comfortable') {
        document.documentElement.setAttribute('data-density', storedDensity);
      }
      const pRaw = window.localStorage.getItem(PLUGIN_KEY);
      if (pRaw) {
        const p = JSON.parse(pRaw) as { id?: string; href?: string };
        if (p?.id && p?.href) setPluginTheme(p.id, p.href);
      }
    } catch {}
    notifyThemeChange();
    reconcilePluginTheme();

    if (typeof MutationObserver === 'function') {
      const mo = new MutationObserver((muts) => {
        for (const m of muts) {
          if (m.attributeName === 'data-theme' || m.attributeName === 'data-density') {
            notifyThemeChange();
            break;
          }
        }
      });
      mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-density'] });
    }

    darkMql?.addEventListener?.('change', () => notifyThemeChange());

    document.addEventListener('imp:theme-plugin', (ev: Event) => {
      const d = (ev as CustomEvent<{ id?: string | null; href?: string | null }>).detail;
      setPluginTheme(d?.id ?? null, d?.href ?? null);
    });

    window.addEventListener('storage', (ev: StorageEvent) => {
      if (ev.key === PLUGIN_KEY) {
        try {
          const p = ev.newValue ? (JSON.parse(ev.newValue) as { id?: string; href?: string }) : null;
          setPluginTheme(p?.id ?? null, p?.href ?? null);
        } catch {}
        return;
      }
      if (ev.key === DENSITY_KEY) {
        const nextD = normalizeDensity(ev.newValue);
        if (nextD === 'compact' || nextD === 'comfortable') document.documentElement.setAttribute('data-density', nextD);
        else document.documentElement.removeAttribute('data-density');
        notifyThemeChange();
        return;
      }
      if (ev.key !== STORAGE_KEY) return;
      const next = normalizeMode(ev.newValue);
      if (next === 'light' || next === 'dark') document.documentElement.setAttribute('data-theme', next);
      else document.documentElement.removeAttribute('data-theme');
      notifyThemeChange();
    });

    window.addEventListener('message', (ev: MessageEvent<unknown>) => {
      const msg = ev.data && typeof ev.data === 'object' ? (ev.data as Record<string, unknown>) : null;
      const src = ev.source as Window | null;
      if (!msg || msg.type !== 'widget.ready' || !src) return;
      if (!Array.from(document.querySelectorAll<HTMLIFrameElement>('iframe.imp-sandbox-frame')).some((f) => f.contentWindow === src)) return;
      const send = () => { try { src.postMessage(buildThemePayload(), '*'); } catch {} };
      send();
      queueMicrotask(send);
    });
  }

  const host = window as unknown as { IMP?: ImpTokensHost; TMUX_WIDGETS?: Record<string, (body: HTMLElement) => void> };
  const imp = (host.IMP = host.IMP || {});
  Object.assign(imp, {
    fmtNumber, fmtCompact, fmtPct, fmtDateTime, fmtRelTime,
    relTime: (ms: number | null | undefined) => fmtRelTime(ms),
    setTheme, getTheme, resolvedTheme, cycleTheme,
    theme: {
      get: getTheme, set: setTheme, resolved: resolvedTheme, cycle: cycleTheme,
      getDensity, setDensity,
      getPlugin: getPluginTheme, setPlugin: setPluginTheme,
      subscribe: (cb: (info: { theme: ThemeMode; resolvedTheme: ResolvedTheme; density: DensityMode }) => void) => {
        themeListeners.add(cb);
        return () => themeListeners.delete(cb);
      },
    },
  });

  const W = (host.TMUX_WIDGETS = host.TMUX_WIDGETS || {});
  W['theme-toggle'] = (body: HTMLElement, pane?: { spec?: { primary?: boolean } }) => {
    const primary = pane?.spec?.primary === true;
    let btn = body.querySelector<HTMLButtonElement>('button[data-widget="theme-toggle"]');
    if (!btn) {
      body.dataset.preserveDom = 'theme-toggle';
      body.replaceChildren();
      btn = Object.assign(document.createElement('button'), { type: 'button', className: 'hdr-icon-btn w-theme-toggle-btn' });
      if (primary) btn.id = 'themeToggleBtn';
      btn.setAttribute('data-widget', 'theme-toggle');
      btn.setAttribute('data-action', 'theme-cycle');
      btn.onclick = () => setTheme(resolvedTheme() === 'dark' ? 'light' : 'dark');
      body.appendChild(btn);
    } else if (primary && btn.id !== 'themeToggleBtn') btn.id = 'themeToggleBtn';
    updateThemeToggleButtons();
  };

  initThemeSync();
})();
