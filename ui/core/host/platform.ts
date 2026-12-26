// Feature-detected PlatformAdapter with web defaults and imp-host-v1 bridge (specs/mobile-native.md).

export interface SafeInsets {
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
  readonly left: number;
  readonly keyboard: number;
}

export interface SharedPayload {
  readonly text?: string;
  readonly url?: string;
  readonly files?: readonly {
    readonly name: string;
    readonly mimeType: string;
    readonly sizeBytes: number;
    readonly blobId: string;
  }[];
}

export type HapticKind = 'selection' | 'light' | 'medium' | 'success' | 'error';
export type StatusBarStyle = 'light-content' | 'dark-content' | 'auto';
export type PushStatus = 'unsupported' | 'prompt' | 'granted' | 'denied';
export type PushMode = 'e2ee' | 'wake';
export type ShellStateStatus = 'ready' | 'failed' | 'needs_rewarm' | 'invalidate';
export type ShellStateReason = 'no_session' | 'version_mismatch' | 'missing_asset' | 'boot_error' | 'schema_changed';

export interface SessionState {
  readonly authenticated: boolean;
  readonly expiresAtMs: number | null;
  readonly deviceId: string | null;
}

export interface ShareOutItem {
  readonly title?: string;
  readonly text?: string;
  readonly url?: string;
}

export interface DeepLinkRoute {
  readonly view: string;
  readonly channel?: string;
  readonly thread?: string;
}

/** Native Low Data Mode and Low Power Mode flags exposed via `constraints.v1`. */
export interface HostConstraints {
  readonly lowData: boolean;
  readonly lowPower: boolean;
}

export interface WarmPolicy {
  readonly warmedUiVersion: string | null;
  readonly warmedSchemaVersion: number | null;
  readonly warmedAtMs: number | null;
  readonly needsRewarm: boolean;
  readonly isExpensive: boolean;
  readonly isConstrained: boolean;
  readonly lowStorage: boolean;
}

export interface WarmReport {
  readonly uiVersion: string;
  readonly assetManifestHash: string;
  readonly schemaVersion: number;
  readonly assetCount: number;
  readonly decodedBytes: number;
}

export interface StatusBarAppearance {
  readonly style: StatusBarStyle;
  readonly backgroundColor?: string;
}

export interface ShellStateReport {
  readonly status: ShellStateStatus;
  readonly uiVersion?: string;
  readonly reason?: ShellStateReason;
}

export interface PlatformAdapter {
  readonly kind: 'web' | 'ios' | 'android';
  readonly bridgeVersion: number;
  readonly capabilities: ReadonlySet<string>;
  readonly auth: {
    getSessionState(): Promise<SessionState>;
    refreshSession(): Promise<boolean>;
    signOut(): Promise<void>;
  };
  readonly push: {
    getStatus(): Promise<PushStatus>;
    enable(mode: PushMode): Promise<boolean>;
    disable(): Promise<void>;
  };
  readonly share: {
    out(item: ShareOutItem): Promise<boolean>;
    onIncoming(fn: (payload: SharedPayload) => void): () => void;
  };
  readonly haptics: { trigger(kind: HapticKind): void };
  readonly statusBar: { setStyle(appearance: StatusBarAppearance): void };
  readonly lifecycle: {
    onResume(fn: (info: { readonly hiddenMs: number }) => void): () => void;
    onPause(fn: () => void): () => void;
    onNetworkChange(fn: (online: boolean) => void): () => void;
    onDeepLink(fn: (route: DeepLinkRoute) => void): () => void;
    onMemoryWarning(fn: () => void): () => void;
  };
  readonly insets: {
    get(): SafeInsets;
    onChange(fn: (insets: SafeInsets) => void): () => void;
  };
  readonly constraints: {
    get(): HostConstraints;
    onChange(fn: (constraints: HostConstraints) => void): () => void;
  };
  readonly offline: {
    getWarmPolicy(): Promise<WarmPolicy>;
    reportWarm(info: WarmReport): Promise<void>;
    reportShellState(state: ShellStateReport): Promise<void>;
    reportQueuedCount(count: number): void;
    clearShellCache(): Promise<void>;
  };
  openExternal(url: string): Promise<boolean>;
  openInstanceSwitcher(): void;
}

export interface PlatformAdapterOptions {
  readonly host?: unknown;
  readonly window?: Window | null;
  readonly document?: Document | null;
  readonly navigator?: Navigator | null;
  readonly now?: () => number;
}

type Rec = Record<string, unknown>;
type Fn = (...a: unknown[]) => unknown;

const F = Object.freeze,
  N = null,
  U = undefined,
  VER = /^[A-Za-z0-9._-]{1,64}$/,
  RTE = /^[A-Za-z0-9._:-]{1,128}$/,
  HEX = /^#[0-9a-fA-F]{6}$/,
  mkS = (s: string): Set<unknown> => new Set(s.split(' ')),
  HAP = mkS('selection light medium success error'),
  SBS = mkS('light-content dark-content auto'),
  PST = mkS('unsupported prompt granted denied'),
  SST = mkS('ready failed needs_rewarm invalidate'),
  SRN = mkS('no_session version_mismatch missing_asset boot_error schema_changed'),
  IK = ['top', 'right', 'bottom', 'left'] as const,
  noop = (): void => {},
  isO = (v: unknown): v is Rec => !!v && typeof v === 'object' && !Array.isArray(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isF = (v: unknown): v is Fn => typeof v === 'function',
  isN = (v: unknown): v is number => Number.isFinite(v),
  isI = (v: unknown, lo: number, hi = Infinity): v is number => Number.isSafeInteger(v) && (v as number) >= lo && (v as number) <= hi,
  pos = (v: unknown): number => isN(v) && v > 0 ? v : 0,
  err = (code: string, m: string, C: ErrorConstructor | TypeErrorConstructor = Error): Error => Object.assign(new C(m), { code }),
  offRef = (nv: Navigator | null): false => { if (nv?.onLine === !1) throw err('network_error', 'Offline', TypeError); return !1; },
  mkIns = (g: (k: string) => unknown, kb: unknown): SafeInsets => F({ top: pos(g('top')), right: pos(g('right')), bottom: pos(g('bottom')), left: pos(g('left')), keyboard: pos(kb) }),
  ZERO = mkIns(() => 0, 0),
  NO_CON: HostConstraints = F({ lowData: !1, lowPower: !1 }),
  NO_SESS: SessionState = F({ authenticated: !1, expiresAtMs: N, deviceId: N }),
  NO_POL: WarmPolicy = F({ warmedUiVersion: N, warmedSchemaVersion: N, warmedAtMs: N, needsRewarm: !1, isExpensive: !1, isConstrained: !1, lowStorage: !1 }),
  roSet = (s: Set<string>): ReadonlySet<string> => {
    let vs = () => s.values(), r: ReadonlySet<string> = F({
      get size() { return s.size; }, has: (v: string) => s.has(v), values: vs, keys: vs, entries: () => s.entries(),
      forEach: (cb: (v: string, k: string, set: ReadonlySet<string>) => void, t?: unknown) => s.forEach((v) => cb.call(t, v, v, r)),
      [Symbol.iterator]: vs,
    });
    return r;
  },
  EMPTY = roSet(new Set()),
  nIns = (r: unknown): SafeInsets => isO(r) ? mkIns((k) => r[k], r.keyboard) : ZERO,
  nCon = (r: unknown): HostConstraints => isO(r) && (r.lowData === !0 || r.lowPower === !0) ? F({ lowData: r.lowData === !0, lowPower: r.lowPower === !0 }) : NO_CON,
  fn = (o: unknown, k: string): Fn | null => isO(o) && isF(o[k]) ? (o[k] as Fn).bind(o) : N,
  sub = (o: unknown, k: string, cb: Fn): (() => void) => { let u = fn(o, k)?.(cb); return isF(u) ? () => { u(); } : noop; },
  on = (t: EventTarget | null | undefined, e: string, cb: () => void): (() => void) => t?.addEventListener ? (t.addEventListener(e, cb), () => t.removeEventListener(e, cb)) : noop,
  both = (a: () => void, b: () => void) => () => { a(); b(); },
  nRoute = (r: unknown): DeepLinkRoute | null => {
    if (!isO(r) || !isS(r.view)) return N;
    let view = r.view.trim(), out: { view: string; channel?: string; thread?: string } = { view };
    if (!RTE.test(view)) return N;
    for (let k of ['channel', 'thread'] as const) {
      let v = r[k];
      if (v == N) continue;
      if (!isS(v)) return N;
      let t = v.trim();
      if (t) { if (!RTE.test(t)) return N; out[k] = t; }
    }
    return F(out);
  },
  nShare = (r: unknown): SharedPayload | null => {
    if (!isO(r)) return N;
    let out: { text?: string; url?: string; files?: NonNullable<SharedPayload['files']> } = {},
      u = isS(r.url) ? validateExternalUrl(r.url) : N;
    if (isS(r.text)) out.text = r.text;
    if (u) out.url = u;
    if (Array.isArray(r.files)) {
      let fs = r.files.flatMap((x) => isO(x) && isS(x.name) && isS(x.mimeType) && isI(x.sizeBytes, 0) && isS(x.blobId) && x.blobId
        ? [F({ name: x.name, mimeType: x.mimeType, sizeBytes: x.sizeBytes, blobId: x.blobId })] : []);
      if (fs.length) out.files = F(fs);
    }
    return F(out);
  },
  cleanShare = (it: ShareOutItem): ShareOutItem | null => {
    if (!isO(it)) return N;
    let out: { title?: string; text?: string; url?: string } = {};
    for (let [k, mx] of [['title', 512], ['text', 16384]] as const) {
      let v = it[k];
      if (v !== U) { if (!isS(v) || v.length > mx) return N; out[k] = v; }
    }
    if (it.url !== U && it.url !== '') { let u = isS(it.url) ? validateExternalUrl(it.url) : N; if (!u) return N; out.url = u; }
    return Object.keys(out).length ? out : N;
  },
  isVer = (v: unknown): v is string => isS(v) && VER.test(v),
  tryCall = (f: Fn | null, ...a: unknown[]): void => { if (f) try { f(...a); } catch {} },
  tryBool = async (f: Fn | null, ...a: unknown[]): Promise<boolean> => { if (!f) return !1; try { return (await f(...a)) === !0; } catch { return !1; } };

/** Validates an outbound `http:`/`https:` URL without credentials or control bytes (<= 8 KiB). */
export function validateExternalUrl(raw: string): string | null {
  if (!isS(raw)) return N;
  let s = raw.trim(), i = s.indexOf('://');
  if (!s || i < 0 || /[\x00-\x20\x7f]/.test(s) || new TextEncoder().encode(s).byteLength > 8192 || s.slice(i + 3).split(/[/?#\\]/, 1)[0]!.includes('@')) return N;
  try {
    let u = new URL(s);
    return (u.protocol === 'http:' || u.protocol === 'https:') && !u.username && !u.password && u.hostname && u.port !== '0' ? u.href : N;
  } catch { return N; }
}

/** Creates a `PlatformAdapter` backed by `window.ImpHost` (`imp-host-v1`) when present, else web defaults. */
export function createPlatformAdapter(o: PlatformAdapterOptions = {}): PlatformAdapter {
  let G = globalThis,
    w = o.window !== U ? o.window : (G.window ?? N),
    d = o.document !== U ? o.document : (w?.document ?? G.document ?? N),
    nv = o.navigator !== U ? o.navigator : (w?.navigator ?? G.navigator ?? N),
    now = o.now ?? Date.now,
    act = (): boolean => { let u = (nv as { userActivation?: { isActive?: boolean } } | null)?.userActivation; return !u || u.isActive === !0; },
    h = 'host' in o ? o.host : (() => { try { return w && w.top === w ? (w as unknown as Rec).ImpHost : N; } catch { return N; } })();

  let hr = isO(h) && (h.kind === 'ios' || h.kind === 'android') && h.bridgeVersion === 1 && (h.protocol === U || h.protocol === 'imp-host-v1') && (h.version === U || h.version === 1) ? h : N,
    cs = new Set<string>(),
    rc = hr?.capabilities;
  if (rc && typeof rc === 'object' && isF((rc as Rec)[Symbol.iterator as unknown as string])) {
    for (let v of rc as Iterable<unknown>) if (isS(v) && v && v.length <= 64) cs.add(v);
  }
  let has = (c: string) => cs.has(c),
    ha = has('auth.session_v1') ? hr?.auth : N,
    hp = hr?.push, hs = hr?.share, hl = hr?.lifecycle, hi = hr?.insets, ho = hr?.offline,
    hc = has('constraints.v1') ? hr?.constraints : N,
    hw = has('offline.shell_warm_v1') ? ho : N,
    getIns = (): SafeInsets => {
      let de = d?.documentElement, s = de && w?.getComputedStyle?.(de), px = (k: string) => parseFloat(s!.getPropertyValue('--imp-inset-' + k));
      return s ? mkIns(px, px('kb')) : ZERO;
    },
    onVis = (hide: boolean, cb: (ms: number) => void): (() => void) => {
      let hid = d?.visibilityState === 'hidden', at = hid ? now() : 0;
      return on(d, 'visibilitychange', () => {
        let v = d?.visibilityState === 'hidden';
        if (v === hid) return;
        if ((hid = v)) { at = now(); if (hide) cb(0); } else if (!hide) cb(Math.max(0, now() - at));
      });
    };

  return F<PlatformAdapter>({
    kind: hr ? (hr.kind as 'ios' | 'android') : 'web',
    bridgeVersion: hr ? 1 : 0,
    capabilities: hr ? roSet(cs) : EMPTY,
    auth: F<PlatformAdapter['auth']>({
      async getSessionState() {
        let r = await fn(ha, 'getSessionState')?.();
        return isO(r) ? F({ authenticated: !!r.authenticated, expiresAtMs: isN(r.expiresAtMs) ? r.expiresAtMs : N, deviceId: isS(r.deviceId) ? r.deviceId : N }) : NO_SESS;
      },
      // Never catch here: transport/offline rejections must stay distinct from `false` (confirmed auth failure).
      async refreshSession() { let f = fn(ha, 'refreshSession'); return f ? (await f()) === !0 : offRef(nv); },
      async signOut() { await fn(ha, 'signOut')?.(); },
    }),
    push: F<PlatformAdapter['push']>({
      async getStatus() { let r = await fn(hp, 'getStatus')?.(); return PST.has(r) ? r as PushStatus : 'unsupported'; },
      async enable(m) { return (m === 'e2ee' || m === 'wake') && (await fn(hp, 'enable')?.(m)) === !0; },
      async disable() { await fn(hp, 'disable')?.(); },
    }),
    share: F<PlatformAdapter['share']>({
      out: async (it) => {
        let ok = hr ? has('share.out_v1') : isF(nv?.share), c = ok && act() ? cleanShare(it) : N;
        return !!c && (hr ? tryBool(fn(hs, 'out'), c) : tryBool(async () => (await nv!.share(c!), !0)));
      },
      onIncoming: (cb) => sub(hs, 'onIncoming', (p) => { let c = nShare(p); if (c) cb(c); }),
    }),
    haptics: F<PlatformAdapter['haptics']>({
      trigger: (k) => { if (has('haptics.v1') && HAP.has(k)) tryCall(fn(hr?.haptics, 'trigger'), k); },
    }),
    statusBar: F<PlatformAdapter['statusBar']>({
      setStyle: (a) => {
        if (!has('status_bar.v1') || !isO(a) || !SBS.has(a.style)) return;
        let b = a.backgroundColor;
        if (b !== U && (!isS(b) || !HEX.test(b))) return;
        tryCall(fn(hr?.statusBar, 'setStyle'), b !== U ? { style: a.style, backgroundColor: b.toLowerCase() } : { style: a.style });
      },
    }),
    lifecycle: F<PlatformAdapter['lifecycle']>({
      onResume: (cb) => has('lifecycle.v1') ? sub(hl, 'onResume', (x) => cb(F({ hiddenMs: pos(isO(x) ? x.hiddenMs : 0) }))) : onVis(!1, (hiddenMs) => cb(F({ hiddenMs }))),
      onPause: (cb) => has('lifecycle.v1') ? sub(hl, 'onPause', () => cb()) : onVis(!0, () => cb()),
      onNetworkChange: (cb) => has('lifecycle.v1') ? sub(hl, 'onNetworkChange', (x) => cb(!!x)) : both(on(w, 'online', () => cb(!0)), on(w, 'offline', () => cb(!1))),
      onDeepLink: (cb) => sub(hl, 'onDeepLink', (x) => { let r = nRoute(x); if (r) cb(r); }),
      onMemoryWarning: (cb) => sub(hl, 'onMemoryWarning', () => cb()),
    }),
    insets: F<PlatformAdapter['insets']>({
      get: () => hr ? nIns(fn(hi, 'get')?.()) : getIns(),
      onChange: (cb) => {
        if (hr) return sub(hi, 'onChange', (x) => cb(nIns(x)));
        let cur = getIns(), chk = () => { let nx = getIns(); if (nx.keyboard !== cur.keyboard || IK.some((k) => nx[k] !== cur[k])) cb(cur = nx); };
        return both(on(w, 'resize', chk), on(w?.visualViewport, 'resize', chk));
      },
    }),
    constraints: F<PlatformAdapter['constraints']>({
      get: () => hc ? nCon(fn(hc, 'get')?.()) : NO_CON,
      onChange: (cb) => sub(hc, 'onChange', (x) => cb(nCon(x))),
    }),
    offline: F<PlatformAdapter['offline']>({
      async getWarmPolicy() {
        let r = await fn(hw, 'getWarmPolicy')?.();
        return isO(r) ? F({
          warmedUiVersion: isVer(r.warmedUiVersion) ? r.warmedUiVersion : N,
          warmedSchemaVersion: isI(r.warmedSchemaVersion, 1) ? r.warmedSchemaVersion : N,
          warmedAtMs: isN(r.warmedAtMs) && r.warmedAtMs >= 0 ? r.warmedAtMs : N,
          needsRewarm: !!r.needsRewarm, isExpensive: !!r.isExpensive, isConstrained: !!r.isConstrained, lowStorage: !!r.lowStorage,
        }) : NO_POL;
      },
      async reportWarm(x) {
        let f = fn(hw, 'reportWarm');
        if (!f) return;
        if (!isO(x) || !isVer(x.uiVersion) || !isVer(x.assetManifestHash) || !isI(x.schemaVersion, 1) || !isI(x.assetCount, 0, 512) || !isI(x.decodedBytes, 0, 33554432)) throw err('invalid_envelope', 'Invalid warm report');
        await f({ uiVersion: x.uiVersion, assetManifestHash: x.assetManifestHash, schemaVersion: x.schemaVersion, assetCount: x.assetCount, decodedBytes: x.decodedBytes });
      },
      async reportShellState(x) {
        let f = fn(hw, 'reportShellState');
        if (!f) return;
        if (!isO(x) || !SST.has(x.status) || (x.uiVersion !== U && !isVer(x.uiVersion)) || (x.reason !== U && !SRN.has(x.reason))) throw err('invalid_envelope', 'Invalid shell state');
        await f({ status: x.status, ...(x.uiVersion !== U && { uiVersion: x.uiVersion }), ...(x.reason !== U && { reason: x.reason }) });
      },
      reportQueuedCount: (n) => { if (isN(n)) tryCall(fn(ho, 'reportQueuedCount'), Math.min(1e4, Math.max(0, Math.trunc(n)))); },
      async clearShellCache() {
        let f = fn(hw, 'clearShellCache');
        if (!f) return;
        if (nv?.onLine === !1) throw err('online_required', 'Online required');
        if (!act()) throw err('user_activation_required', 'User gesture required');
        await f();
      },
    }),
    openExternal: async (url) => {
      let u = (hr || isF(w?.open)) && act() ? validateExternalUrl(url) : N;
      return !!u && (hr ? tryBool(fn(hr, 'openExternal'), u) : tryBool(() => (w!.open(u!, '_blank', 'noopener,noreferrer'), !0)));
    },
    openInstanceSwitcher: () => { if (has('switcher.v1')) tryCall(fn(hr, 'openInstanceSwitcher')); },
  });
}

let def: PlatformAdapter | null = N;
/** Returns the lazily constructed `PlatformAdapter` for the current window. */
export const getPlatformAdapter = (): PlatformAdapter => def ??= createPlatformAdapter();
