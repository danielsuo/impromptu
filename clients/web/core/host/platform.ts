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
export type BackgroundRuntimeSurface = 'native' | 'pwa' | 'browser' | 'frame';
export type BackgroundTier = 'native' | 'webpush' | 'ios-install-required' | 'unsupported';
export type ShellStateStatus = 'ready' | 'failed' | 'needs_rewarm' | 'invalidate';
export type ShellStateReason = 'no_session' | 'version_mismatch' | 'missing_asset' | 'boot_error' | 'schema_changed';

export interface BackgroundBadges {
  readonly unread: number;
  readonly mentions: number;
  readonly waiting: number;
  readonly decide: number;
  readonly needsYou?: number;
}

export interface StagedDeltaRecord {
  readonly v: 1;
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly storeUid?: string;
  readonly schemaVersion?: number;
  readonly revEpoch?: string;
  readonly aclEpoch?: number;
  readonly viewerScope?: string;
  readonly sinceSeq: number;
  readonly headSeq: number;
  readonly eventsFloorSeq: number;
  readonly nextSince?: number;
  readonly hasMore?: boolean;
  readonly truncated?: boolean;
  readonly resyncRequired: boolean;
  readonly badges: BackgroundBadges;
  readonly messages: readonly Record<string, unknown>[];
  readonly threads: readonly Record<string, unknown>[];
  readonly inbox: readonly Record<string, unknown>[];
  readonly brief: readonly Record<string, unknown>[];
  readonly events?: readonly Record<string, unknown>[];
  readonly stagedSyncJson?: string;
  readonly tsMs?: number;
}

export type BackgroundOutboxReceiptStatus = 'acked' | 'conflict' | 'failed' | 'unknown' | 'not_found';

export interface BackgroundOutboxHint {
  readonly clientOpId: string;
  readonly storeId: string;
  readonly door: 'two-way' | 'one-way';
  readonly kind: string;
  readonly createdAt: number;
  readonly needsProbe?: boolean;
  readonly preconditions?: readonly unknown[];
  readonly ops?: readonly unknown[];
  readonly blobBase64?: string;
  readonly mimeType?: string;
  readonly filename?: string;
  readonly blobId?: string;
}

export interface BackgroundOutboxReceipt {
  readonly clientOpId: string;
  readonly storeId: string;
  readonly kind: string;
  readonly status: BackgroundOutboxReceiptStatus;
  readonly deduped: boolean;
  readonly seq?: number;
  readonly blobId?: string;
  readonly httpStatus?: number;
  readonly settledAtMs: number;
}

export interface BackgroundCapabilities {
  readonly surface: BackgroundRuntimeSurface;
  readonly tier: BackgroundTier;
  readonly nativePush: boolean;
  readonly nativeBackground: boolean;
  readonly pushSupported: boolean;
  readonly badging: boolean;
  readonly backgroundSync: boolean;
  readonly periodicSync: boolean;
  readonly requiresInstall: boolean;
  readonly suppressedWebPush: boolean;
}

export interface DetectBackgroundOptions {
  readonly window?: Window | null;
  readonly navigator?: Navigator | null;
  readonly serviceWorkerRegistration?: ServiceWorkerRegistration | null;
}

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
  readonly store?: string;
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

/** Canonical `imp-host-v1` capability identifiers (1:1 with iOS `ImpromptuConstants.impHostCapabilities`). */
export type ImpHostCapability =
  | 'auth.session_v1'
  | 'push.v1'
  | 'push.relay_e2ee_v1'
  | 'push.relay_wake_v1'
  | 'background.delta_v1'
  | 'background.outbox_v1'
  | 'haptics.v1'
  | 'lifecycle.v1'
  | 'insets.v1'
  | 'constraints.v1'
  | 'status_bar.v1'
  | 'live_activity.v1'
  | 'offline.shell_warm_v1'
  | 'switcher.v1';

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
  readonly background: {
    setBadge(count: number): Promise<boolean>;
    clearBadge(): Promise<boolean>;
    drainStagedDeltas(): Promise<readonly StagedDeltaRecord[]>;
    onStagedDelta(fn: (delta: StagedDeltaRecord) => void): () => void;
    handoffOutbox(items: readonly BackgroundOutboxHint[]): Promise<boolean>;
    drainOutboxReceipts(): Promise<readonly BackgroundOutboxReceipt[]>;
    onOutboxReceipts(fn: (receipts: readonly BackgroundOutboxReceipt[]) => void): () => void;
    clearStagedDeltas(storeId?: string): Promise<void>;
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
  G = globalThis,
  N = null,
  U = undefined,
  VER = /^[A-Za-z0-9._-]{1,64}$/,
  SPC = /^[a-z0-9][a-z0-9._-]{0,63}$/,
  RTE = /^[A-Za-z0-9._:-]{1,128}$/,
  HEX = /^#[0-9a-fA-F]{6}$/,
  sp = (s: string): string[] => s.split(' '),
  mkS = (s: string): Set<unknown> => new Set(sp(s)),
  hasAny = (s: { has(v: string): boolean }, ks: string): boolean => sp(ks).some((k) => s.has(k)),
  EA = F([] as const),
  HAP = mkS('selection light medium success error'),
  SBS = mkS('light-content dark-content auto'),
  PST = mkS('unsupported prompt granted denied'),
  SST = mkS('ready failed needs_rewarm invalidate'),
  SRN = mkS('no_session version_mismatch missing_asset boot_error schema_changed'),
  RST = mkS('acked conflict failed unknown not_found'),
  FORB = mkS('__proto__ constructor prototype access_token refresh_token accessToken refreshToken relay_token revoke_secret sender_tag live_activity_token push_token private_key hpke_private_key proxy_headers auth_token imp_ui_session imp_ui_device __Host-imp_ui_session __Host-imp_ui_device'),
  B64 = /^[A-Za-z0-9+/]+={0,2}$/,
  MIME = /^[A-Za-z0-9.+-]+\/[A-Za-z0-9.+-]+$/,
  TE = typeof TextEncoder === 'function' ? new TextEncoder() : N,
  bLen = (s: string): number => TE ? TE.encode(s).byteLength : s.length * 3,
  OB_CAP = 65280,
  IK = sp('top right bottom left') as ('top' | 'right' | 'bottom' | 'left')[],
  noop = (): void => {},
  isO = (v: unknown): v is Rec => !!v && typeof v === 'object' && !Array.isArray(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isF = (v: unknown): v is Fn => typeof v === 'function',
  isN = (v: unknown): v is number => Number.isFinite(v),
  isTs = (v: unknown): v is number => isN(v) && v >= 0 && v <= Number.MAX_SAFE_INTEGER,
  isI = (v: unknown, lo: number, hi = Infinity): v is number => Number.isSafeInteger(v) && (v as number) >= lo && (v as number) <= hi,
  pos = (v: unknown): number => isN(v) && v > 0 ? v : 0,
  err = (code: string, m: string, C: ErrorConstructor | TypeErrorConstructor = Error): Error => Object.assign(new C(m), { code }),
  offRef = (nv: Navigator | null): false => { if (nv?.onLine === !1) throw err('network_error', 'Offline', TypeError); return !1; },
  mkIns = (g: (k: string) => unknown, kb: unknown): SafeInsets => {
    let o: Rec = { keyboard: pos(kb) };
    for (let k of IK) o[k] = pos(g(k));
    return F(o as unknown as SafeInsets);
  },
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
  isSpc = (v: unknown): v is string => isS(v) && v !== 'all' && SPC.test(v),
  nRoute = (r: unknown): DeepLinkRoute | null => {
    if (!isO(r) || !isS(r.view)) return N;
    let view = r.view.trim(), out: { view: string; store?: string; channel?: string; thread?: string } = { view };
    if (!RTE.test(view)) return N;
    if (r.store != N) { if (!isSpc(r.store)) return N; out.store = r.store; }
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
  OP_ID = /^[\w.:-]{1,128}$/,
  isOpId = (v: unknown): v is string => isS(v) && !/^\.\.?$/.test(v) && OP_ID.test(v),
  isFrameWin = (w: Window | null): boolean => {
    if (!w) return !1;
    try { if (w.top && w.top !== w) return !0; } catch { return !0; }
    try { if ((w as unknown as Rec).origin === 'null') return !0; } catch { return !0; }
    return !1;
  },
  sn = (k: string): string => k.replace(/[A-Z]/g, (c) => '_' + c.toLowerCase()),
  gv = (r: Rec, k: string): unknown => r[k] ?? r[sn(k)],
  gs = (r: Rec, k: string): string => { let a = r[k], b = isS(a) ? a : r[sn(k)]; return isS(b) ? b : ''; },
  gt = (r: Rec, k: string): string => gs(r, k).trim(),
  nBadges = (r: unknown): BackgroundBadges => {
    let o = isO(r) ? r : {}, b: Rec = {}, ny = gv(o, 'needsYou');
    for (let k of sp('unread mentions waiting decide')) b[k] = isI(o[k], 0, 999999) ? o[k] : 0;
    if (isI(ny, 0, 999999)) b.needsYou = ny;
    return F(b as unknown as BackgroundBadges);
  },
  arrO = (v: unknown): readonly Rec[] => Array.isArray(v) ? F(v.filter(isO).slice(0, 100)) : EA,
  nDelta = (r: unknown): StagedDeltaRecord | null => {
    if (!isO(r) || (r.v !== U && r.v !== 1)) return N;
    let iid = gs(r, 'instanceId'), ph = gt(r, 'principalHash'), sid = gt(r, 'storeId'),
      ss = gv(r, 'sinceSeq') ?? 0, hs = gv(r, 'headSeq'), ef = gv(r, 'eventsFloorSeq') ?? 0;
    if (!isVer(iid) || !ph || !sid || !isI(hs, 0) || !isI(ss, 0) || !isI(ef, 0)) return N;
    let o: Rec = {
      v: 1, instanceId: iid, principalHash: ph, storeId: sid, sinceSeq: ss, headSeq: hs, eventsFloorSeq: ef,
      resyncRequired: gv(r, 'resyncRequired') === !0, badges: nBadges(r.badges),
    };
    for (let k of sp('messages threads inbox brief')) o[k] = arrO(r[k]);
    for (let k of sp('storeUid revEpoch viewerScope')) { let v = gt(r, k); if (v) o[k] = v; }
    for (let k of sp('schemaVersion aclEpoch nextSince')) { let v = gv(r, k); if (isI(v, +(k[0] === 's'))) o[k] = v; }
    for (let k of sp('hasMore truncated')) if (gv(r, k) === !0) o[k] = !0;
    if (Array.isArray(r.events)) o.events = arrO(r.events);
    let sj = gs(r, 'stagedSyncJson'), ts = gv(r, 'tsMs');
    if (sj.length <= 262144 && sj.trim() && bLen(sj) <= 262144) o.stagedSyncJson = sj;
    if (isN(ts) && ts >= 0) o.tsMs = ts;
    return F(o as unknown as StagedDeltaRecord);
  },
  safeJ = (v: unknown, d: number, seen = new Set<unknown>()): boolean => {
    if (d > 16) return !1;
    if (v === N || typeof v === 'boolean' || isS(v)) return !0;
    if (typeof v === 'number') return isN(v);
    if (typeof v !== 'object' || seen.has(v)) return !1;
    seen.add(v);
    let ok = !0;
    if (Array.isArray(v)) {
      for (let i = 0; i < v.length && ok; i++) ok = safeJ(v[i], d + 1, seen);
    } else {
      let pr = Object.getPrototypeOf(v);
      if (pr !== Object.prototype && pr !== N) ok = !1;
      else for (let k of Object.getOwnPropertyNames(v)) {
        if (FORB.has(k)) { ok = !1; break; }
        let val = (v as Rec)[k];
        if (val !== U && !safeJ(val, d + 1, seen)) { ok = !1; break; }
      }
    }
    seen.delete(v);
    return ok;
  },
  nOutbox = (items: readonly BackgroundOutboxHint[]): readonly [BackgroundOutboxHint, number][] =>
    items.flatMap((x): [BackgroundOutboxHint, number][] => {
      if (!isO(x) || !isOpId(x.clientOpId) || !isS(x.storeId)) return [];
      let sid = x.storeId.trim();
      if (!RTE.test(sid) || (x.door !== 'two-way' && x.door !== 'one-way') || !isS(x.kind) || !x.kind.length || x.kind.length > 64 || !isTs(x.createdAt)) return [];
      let base: BackgroundOutboxHint = F({
        clientOpId: x.clientOpId, storeId: sid, door: x.door, kind: x.kind, createdAt: x.createdAt,
        ...(x.needsProbe === !0 ? { needsProbe: !0 } : {}),
      });
      if (x.door === 'two-way') {
        let cand: BackgroundOutboxHint | null = N;
        if (Array.isArray(x.ops) && x.ops.length > 0 && safeJ(x.ops, 4) && (x.preconditions === U || (Array.isArray(x.preconditions) && safeJ(x.preconditions, 4)))) {
          cand = F({ ...base, ...(x.preconditions?.length ? { preconditions: x.preconditions } : {}), ops: x.ops });
        } else if (isS(x.blobBase64) && x.blobBase64.length > 0 && x.blobBase64.length % 4 === 0 && B64.test(x.blobBase64)) {
          let mt = isS(x.mimeType) && x.mimeType.length <= 128 && MIME.test(x.mimeType) ? x.mimeType : 'application/octet-stream',
            fnm = isS(x.filename) && x.filename.length > 0 && x.filename.length <= 255 && !/[\\/]/.test(x.filename) ? x.filename : U,
            bid = isOpId(x.blobId) ? x.blobId : U;
          cand = F({ ...base, blobBase64: x.blobBase64, mimeType: mt, ...(fnm ? { filename: fnm } : {}), ...(bid ? { blobId: bid } : {}) });
        }
        if (cand) {
          let sz = bLen(JSON.stringify(cand));
          if (sz <= OB_CAP) return [[cand, sz]];
        }
      }
      return [[base, bLen(JSON.stringify(base))]];
    }).slice(0, 100),
  nRcpt = (r: unknown): BackgroundOutboxReceipt | null => {
    if (!isO(r)) return N;
    let oid = gv(r, 'clientOpId'), sid = gt(r, 'storeId'), k = r.kind, st = r.status,
      sa = gv(r, 'settledAtMs'), bi = gv(r, 'blobId'), hs = gv(r, 'httpStatus');
    if (!isOpId(oid) || !RTE.test(sid) || !isS(k) || !k.length || k.length > 64 || !RST.has(st) || !isTs(sa)) return N;
    let o: Rec = { clientOpId: oid, storeId: sid, kind: k, status: st, deduped: r.deduped === !0, settledAtMs: sa };
    if (isI(r.seq, 0)) o.seq = r.seq;
    if (isOpId(bi)) o.blobId = bi;
    if (isI(hs, 100, 599)) o.httpStatus = hs;
    return F(o as unknown as BackgroundOutboxReceipt);
  },
  nRcpts = (r: unknown): readonly BackgroundOutboxReceipt[] =>
    Array.isArray(r) ? F(r.map(nRcpt).filter((x): x is BackgroundOutboxReceipt => !!x).slice(0, 200)) : EA,
  tryCall = (f: Fn | null, ...a: unknown[]): void => { if (f) try { f(...a); } catch {} },
  tryBool = async (f: Fn | null, ...a: unknown[]): Promise<boolean> => { if (!f) return !1; try { return (await f(...a)) === !0; } catch { return !1; } };

/** Validates an outbound `http:`/`https:` URL without credentials or control bytes (<= 8 KiB). */
export function validateExternalUrl(raw: string): string | null {
  if (!isS(raw)) return N;
  let s = raw.trim(), i = s.indexOf('://');
  if (!s || i < 0 || /[\x00-\x20\x7f]/.test(s) || bLen(s) > 8192 || s.slice(i + 3).split(/[/?#\\]/, 1)[0]!.includes('@')) return N;
  try {
    let u = new URL(s);
    return (u.protocol === 'http:' || u.protocol === 'https:') && !u.username && !u.password && u.hostname && u.port !== '0' ? u.href : N;
  } catch { return N; }
}

/** Creates a `PlatformAdapter` backed by `window.ImpHost` (`imp-host-v1`) when present, else web defaults. */
export function createPlatformAdapter(o: PlatformAdapterOptions = {}): PlatformAdapter {
  let w = o.window !== U ? o.window : (G.window ?? N),
    d = o.document !== U ? o.document : (w?.document ?? G.document ?? N),
    nv = o.navigator !== U ? o.navigator : (w?.navigator ?? G.navigator ?? N),
    now = o.now ?? Date.now,
    subframe = isFrameWin(w),
    act = (): boolean => { let u = (nv as { userActivation?: { isActive?: boolean } } | null)?.userActivation; return !u || u.isActive === !0; },
    h = subframe ? N : ('host' in o ? o.host : (() => { try { return w && w.top === w ? (w as unknown as Rec).ImpHost : N; } catch { return N; } })());

  let hr = !subframe && isO(h) && (h.kind === 'ios' || h.kind === 'android') && h.bridgeVersion === 1 && (h.protocol === U || h.protocol === 'imp-host-v1') && (h.version === U || h.version === 1) ? h : N,
    cs = new Set<string>(),
    rc = hr?.capabilities;
  if (rc && typeof rc === 'object' && isF((rc as Rec)[Symbol.iterator as unknown as string])) {
    for (let v of rc as Iterable<unknown>) if (isS(v) && v && v.length <= 64) cs.add(v);
  }
  let has = (c: ImpHostCapability) => cs.has(c),
    ha = has('auth.session_v1') ? hr?.auth : N,
    hp = hr?.push, hs = hr?.share, hl = hr?.lifecycle, hi = has('insets.v1') ? hr?.insets : N, ho = hr?.offline,
    hc = has('constraints.v1') ? hr?.constraints : N,
    hw = has('offline.shell_warm_v1') ? ho : N,
    hb = hasAny(cs, 'background.v1 background.delta_v1 background.outbox_v1') ? hr?.background : N,
    hbd = hasAny(cs, 'background.v1 background.delta_v1') ? hb : N,
    hbo = hasAny(cs, 'background.v1 background.outbox_v1') ? hb : N,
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
        let f = fn(hs, 'out'), c = (f || isF(nv?.share)) && act() ? cleanShare(it) : N;
        return !!c && (f ? tryBool(f, c) : tryBool(async () => (await nv!.share(c!), !0)));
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
      get: () => hi ? nIns(fn(hi, 'get')?.()) : getIns(),
      onChange: (cb) => {
        if (hi) return sub(hi, 'onChange', (x) => cb(nIns(x)));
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
        let { uiVersion, assetManifestHash, schemaVersion, assetCount, decodedBytes } = x;
        await f({ uiVersion, assetManifestHash, schemaVersion, assetCount, decodedBytes });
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
    background: F<PlatformAdapter['background']>({
      async setBadge(count) {
        if (subframe || !isN(count)) return !1;
        let c = Math.min(999999, Math.max(0, Math.trunc(count))), f = !hr && fn(nv, 'setAppBadge');
        return hr ? tryBool(fn(hb, 'setBadge'), c) : !!f && tryBool(async () => (await f(c), !0));
      },
      async clearBadge() {
        let f = !subframe && !hr && fn(nv, 'clearAppBadge');
        return !subframe && (hr ? tryBool(fn(hb, 'clearBadge')) : !!f && tryBool(async () => (await f(), !0)));
      },
      async drainStagedDeltas() {
        if (subframe || !hbd) return EA;
        try {
          let r = await fn(hbd, 'drainStagedDeltas')?.();
          return Array.isArray(r) ? F(r.map(nDelta).filter((x): x is StagedDeltaRecord => !!x)) : EA;
        } catch { return EA; }
      },
      onStagedDelta: (cb) => subframe || !hbd ? noop : sub(hbd, 'onStagedDelta', (x) => { let d = nDelta(x); if (d) cb(d); }),
      async handoffOutbox(items) {
        if (subframe || !hbo || !Array.isArray(items)) return !1;
        let f = fn(hbo, 'handoffOutbox'), clean = f ? nOutbox(items) : [];
        if (!clean.length) return !1;
        let batch: BackgroundOutboxHint[] = [], used = 0, ok = !0;
        for (let [it, sz] of clean) {
          let sep = batch.length ? 1 : 0;
          if (batch.length && used + sep + sz > OB_CAP) {
            if (!(await tryBool(f, batch))) ok = !1;
            batch = []; used = 0;
          }
          batch.push(it); used += (batch.length > 1 ? 1 : 0) + sz;
        }
        return batch.length ? (await tryBool(f, batch)) && ok : ok;
      },
      async drainOutboxReceipts() {
        if (subframe || !hbo) return EA;
        try { return nRcpts(await fn(hbo, 'drainOutboxReceipts')?.()); } catch { return EA; }
      },
      onOutboxReceipts: (cb) => subframe || !hbo ? noop : sub(hbo, 'onOutboxReceipts', (x) => { let rs = nRcpts(x); if (rs.length) cb(rs); }),
      async clearStagedDeltas(storeId) {
        let f = !subframe && (storeId === U || isSpc(storeId)) ? fn(hbd, 'clearStagedDeltas') : N;
        if (f) try { await (storeId === U ? f() : f(storeId)); } catch {}
      },
    }),
    openExternal: async (url) => {
      let u = (hr || isF(w?.open)) && act() ? validateExternalUrl(url) : N;
      return !!u && (hr ? tryBool(fn(hr, 'openExternal'), u) : tryBool(() => (w!.open(u!, '_blank', 'noopener,noreferrer'), !0)));
    },
    openInstanceSwitcher: () => { if (has('switcher.v1')) tryCall(fn(hr, 'openInstanceSwitcher')); },
  });
}

/** Validates a strict canonical space identifier (lowercase, untrimmed, excluding `all`). */
export const isValidSpaceId: (raw: unknown) => raw is string = isSpc;

/** Normalizes a staged push delta record, requiring non-empty instance, principalHash, and storeId. */
export const normalizeStagedDelta: (raw: unknown) => StagedDeltaRecord | null = nDelta;

/** Feature-detects the active background-update runtime surface and capability tier. */
export function detectBackgroundCapabilities(
  adapter: PlatformAdapter,
  o: DetectBackgroundOptions = {},
): BackgroundCapabilities {
  let w = o.window !== U ? o.window : (G.window ?? N),
    nv = o.navigator !== U ? o.navigator : (w?.navigator ?? G.navigator ?? N),
    reg = o.serviceWorkerRegistration ?? N,
    base: BackgroundCapabilities = {
      surface: 'frame', tier: 'unsupported', nativePush: !1, nativeBackground: !1,
      pushSupported: !1, badging: !1, backgroundSync: !1, periodicSync: !1,
      requiresInstall: !1, suppressedWebPush: !0,
    };
  if (isFrameWin(w)) return F(base);
  if (adapter.kind !== 'web') {
    let cs = adapter.capabilities,
      nativePush = hasAny(cs, 'push.relay_e2ee_v1 push.relay_wake_v1 push.v1'),
      nativeBackground = hasAny(cs, 'background.v1 background.delta_v1 background.outbox_v1');
    return F({ ...base, surface: 'native', tier: 'native', nativePush, nativeBackground, pushSupported: nativePush, badging: nativeBackground });
  }
  const mm = (q: string) => w?.matchMedia?.(`(display-mode: ${q})`)?.matches,
    standalone = !!(mm('standalone') || mm('minimal-ui') || (nv as unknown as Rec | null)?.standalone === !0),
    isIos = isIosNavigator(nv),
    hasSw = !!nv?.serviceWorker,
    hasPm = !!(hasSw && (reg?.pushManager || (w as unknown as Rec | null)?.PushManager)),
    badging = !!(isF((nv as unknown as Rec | null)?.setAppBadge) && isF((nv as unknown as Rec | null)?.clearAppBadge)),
    swCap = (k: string, mg: string) => !!(hasSw && (reg ? isO((reg as unknown as Rec)[k]) && isF(((reg as unknown as Rec)[k] as Rec).register) : isF((w as unknown as Rec | null)?.[mg]))),
    backgroundSync = swCap('sync', 'SyncManager'),
    periodicSync = swCap('periodicSync', 'PeriodicSyncManager'),
    requiresInstall = isIos && !standalone && !hasPm,
    tier: BackgroundTier = hasPm ? 'webpush' : requiresInstall ? 'ios-install-required' : 'unsupported';
  return F({
    ...base, surface: standalone ? 'pwa' : 'browser', tier,
    pushSupported: hasPm, badging, backgroundSync, periodicSync, requiresInstall, suppressedWebPush: !1,
  });
}

/** Minimal navigator subset for shared UA/touch platform detection. */
export interface NavigatorUaLike {
  readonly userAgent?: string;
  readonly maxTouchPoints?: number;
  readonly userAgentData?: { readonly mobile?: boolean } | null;
}

function navUa(nv?: NavigatorUaLike | null): string { return isS(nv?.userAgent) ? nv.userAgent : ''; }
/** Returns `true` for iOS and iPadOS (including desktop-mode iPadOS Safari/WKWebView). */
export function isIosNavigator(nv?: NavigatorUaLike | null): boolean {
  const ua = navUa(nv);
  return /iP(?:hone|ad|od)/i.test(ua) || (/Macintosh/i.test(ua) && (nv?.maxTouchPoints ?? 0) > 1);
}
/** Returns `true` for embedded Android/legacy-Capacitor WebView user agents. */
export function isWebViewNavigator(nv?: NavigatorUaLike | null): boolean { return /\bwv\b|Capacitor/i.test(navUa(nv)); }
/** Returns `true` for mobile/tablet browsers (Android, iOS/iPadOS, `Mobi*`, WebView, or `userAgentData.mobile`). */
export function isMobileNavigator(nv?: NavigatorUaLike | null): boolean {
  return nv?.userAgentData?.mobile === !0 || /Mobi|Android/i.test(navUa(nv)) || isIosNavigator(nv) || isWebViewNavigator(nv);
}

let def: PlatformAdapter | null = N;
/** Returns the lazily constructed `PlatformAdapter` for the current window. */
export const getPlatformAdapter = (): PlatformAdapter => def ??= createPlatformAdapter();
