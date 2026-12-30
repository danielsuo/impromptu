/**
 * Self-contained ambient declarations for `surface_verify.rs` bounded `tsc --strict`
 * validation of sandboxed `@imp/*` ESM blocks inside `<imp-frame>` (`/api/frame/{cap}`),
 * backed by the v2 CORS `/assets/<sha16>/ui/*` importmap and `window.impFrame` bridge
 * from `frame.rs`.
 */

declare module '@imp/theme' {
  export type ColorSchemePref = 'system' | 'light' | 'dark';
  export type ContrastPref = 'system' | 'normal' | 'more';
  export type DensityPreset = 'compact' | 'default' | 'comfortable';
  export interface ThemeSummary {
    readonly id: string;
    readonly title: string;
    readonly description?: string;
    readonly mode: 'both' | 'light' | 'dark';
  }
  export interface ThemePrefs {
    readonly theme: string;
    readonly scheme: ColorSchemePref;
    readonly contrast: ContrastPref;
    readonly density: number;
    readonly textScale: number;
    readonly reducedMotion: 'system' | boolean;
  }
  export interface ResolvedTheme {
    readonly id: string;
    readonly revision: number;
    readonly scheme: 'light' | 'dark';
    readonly contrast: 'normal' | 'more';
    readonly tokens: Readonly<Record<string, string>>;
  }
  export const BUILTIN_THEME_IDS: readonly string[];
  export const THEME_STORAGE_KEY: 'imp:theme';
  export function getThemePrefs(): ThemePrefs;
  export function getResolvedTheme(): ResolvedTheme;
  export function listThemes(): readonly ThemeSummary[];
  export function setTheme(theme: string, opts?: Record<string, unknown>): void;
  export function onThemeChange(cb: (resolved: ResolvedTheme) => void): () => void;
}

declare module '@imp/core/motion' {
  export type MotionTier = 'instant' | 'fast' | 'normal' | 'exit' | 'spatial';
  export const MOTION_DURATION_MS: Readonly<Record<MotionTier, number>>;
  export const MOTION_EASING: Readonly<Record<'standard' | 'exit' | 'spring' | 'bounce', string>>;
  export const LOADING_DELAY_MS: 120;
  export const WARM_HANDOFF_MS: 300;
  export function isHydrating(): boolean;
  export function withHydrating<T>(fn: () => T): T;
  export function getMotionScale(root?: Element | null): number;
  export function isReducedMotion(root?: Element | null): boolean;
  export function tierDurationMs(tier: MotionTier, root?: Element | null): number;
  export function spring(initial: number, opts?: Record<string, unknown>): {
    get(): number;
    set(target: number): void;
    destroy(): void;
  };
  export function presence(el: HTMLElement, open: (() => boolean) | { readonly value: boolean }, opts?: Record<string, unknown>): unknown;
  export function glide(el: HTMLElement, to: HTMLElement, opts?: Record<string, unknown>): void;
  export function hapticTick(kind?: 'selection' | 'threshold' | 'confirm'): void;
}

declare module '@imp/core/doors' {
  export type DoorClass = 'read' | 'two-way' | 'one-way';
  export type Capability =
    | 'ui.read'
    | 'ui.navigate'
    | 'ui.layout'
    | 'state.read'
    | 'state.write'
    | 'agent.spawn'
    | 'shell'
    | (string & {});
  export interface CapabilityManifest {
    readonly reads?: readonly string[];
    readonly writes?: readonly string[];
    readonly capabilities: readonly Capability[];
    readonly tainted?: boolean;
  }
  export class DoorError extends Error {
    readonly code: 'E_CONFIRM_SEALED' | 'E_CONFIRM_TIMEOUT' | 'E_VERSION_CONFLICT';
  }
  export const CONFIRM_TIMEOUT_MS: 120_000;
  export const HUMAN_UNDO_LIMIT: 50;
  export const AGENT_BATCH_LIMIT: 32;
  export const DEFAULT_COALESCE_MS: 600;
  export const CONFIRM_MAX_QUEUED: 4;
  export const FIRST_PARTY_MANIFEST: CapabilityManifest;
  export function isReadOnlyCapability(cap: Capability): boolean;
  export function clampTaintedManifest(manifest: CapabilityManifest): CapabilityManifest;
  export function canRead(scope: string, manifest: CapabilityManifest): boolean;
  export function canWrite(scope: string, manifest: CapabilityManifest): boolean;
  export function can(cap: Capability, manifest: CapabilityManifest | null | undefined): boolean;
}

declare module '@imp/core/format' {
  export const MISSING_VALUE: '—';
  export function formatNumber(value: number | null | undefined, opts?: Record<string, unknown>): string;
  export function formatCount(value: number | null | undefined, opts?: Record<string, unknown>): string;
  export function formatSI(value: number | null | undefined, opts?: Record<string, unknown>): string;
  export function formatBytes(value: number | null | undefined, opts?: Record<string, unknown>): string;
  export function formatRate(value: number | null | undefined, opts?: Record<string, unknown>): string;
  export function formatPercent(ratio: number | null | undefined, opts?: Record<string, unknown>): string;
  export function formatDuration(ms: number | null | undefined, opts?: Record<string, unknown>): string;
  export function formatDate(value: number | Date | string | null | undefined, opts?: Record<string, unknown>): string;
  export function formatRelativeTime(value: number | Date | string | null | undefined, opts?: Record<string, unknown>): string;
  export function isSafeUrl(url: string): boolean;
}

declare module '@imp/core/reactive' {
  export interface ReadonlySignal<T> { readonly value: T; peek(): T; }
  export interface Signal<T> extends ReadonlySignal<T> { value: T; }
  export function signal<T>(val: T, opts?: Record<string, unknown>): Signal<T>;
  export function computed<T>(fn: () => T, opts?: Record<string, unknown>): ReadonlySignal<T>;
  export function batch<T>(fn: () => T): T;
  export function untrack<T>(fn: () => T): T;
  export function effect(fn: () => void | (() => void), opts?: Record<string, unknown>): () => void;
}

declare module '@imp/components/badge.js' {
  export type BadgeTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';
  export type BadgeVariant = 'soft' | 'solid' | 'outline' | 'dot';
  export type BadgeSize = 'sm' | 'md' | 'lg';
  export class ImpBadge extends HTMLElement {
    tone: BadgeTone;
    variant: BadgeVariant;
    size: BadgeSize;
    dot: boolean;
  }
  export function defineBadge(): void;
}

declare module '@imp/components/button.js' {
  export class ImpButton extends HTMLElement {
    variant: 'primary' | 'secondary' | 'outline' | 'ghost' | 'danger';
    size: 'sm' | 'md' | 'lg';
    tone: 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';
    disabled: boolean;
  }
  export function defineButton(): typeof ImpButton;
}

declare module '@imp/components/callout.js' {
  export class ImpCallout extends HTMLElement {
    tone: 'info' | 'success' | 'warning' | 'danger';
    title: string;
    dismissible: boolean;
    readonly dismissed: boolean;
    dismiss(): void;
    show(): void;
  }
  export function defineCallout(): void;
}

declare module '@imp/components/chip.js' {
  export class ImpChip extends HTMLElement {}
  export function defineChip(): void;
}

declare module '@imp/components/decision_card.js' {
  export class ImpDecisionCard extends HTMLElement {
    kind: string;
    selected: boolean;
  }
  export function defineDecisionCard(): typeof ImpDecisionCard;
  export function normalizeDecisionText(raw: string): string;
  export function isDuplicateDecisionText(candidate: string, shown: string, exact?: boolean): boolean;
  export function setDecisionLine(
    doc: Document,
    el: HTMLElement,
    label: string | null | undefined,
    text: string,
    opts?: { readonly formatText?: (cleanText: string) => string; readonly labelClass?: string },
  ): boolean;
  export function renderDecisionPacket(
    doc: Document,
    data: Readonly<Record<string, unknown>>,
    opts?: Readonly<Record<string, unknown>>,
  ): HTMLElement;
}

declare module '@imp/components/icon.js' {
  export class ImpIcon extends HTMLElement { name: string; }
  export function defineIcon(): void;
}

declare module '@imp/components/kpi.js' {
  export class ImpKpi extends HTMLElement {}
  export function defineKpi(): typeof ImpKpi;
}

declare module '@imp/components/list.js' {
  export class ImpList<T = unknown> extends HTMLElement { items: readonly T[]; }
  export function defineList(): typeof ImpList;
}

declare module '@imp/components/markdown.js' {
  export class ImpMarkdown extends HTMLElement { text: string; }
  export function defineMarkdown(): void;
}

declare module '@imp/components/meter.js' {
  export class ImpMeter extends HTMLElement { value: number; max: number; }
  export function defineMeter(): void;
}

declare module '@imp/components/progress.js' {
  export class ImpProgress extends HTMLElement { value: number; max: number; }
  export function defineProgress(): void;
}

declare module '@imp/components/row.js' {
  export class ImpRow extends HTMLElement {}
  export function defineRow(): typeof ImpRow;
}

declare module '@imp/components/section.js' {
  export class ImpSection extends HTMLElement { title: string; open: boolean; }
  export function defineSection(): void;
}

declare module '@imp/components/swipe_helpers.js' {
  export type SwipeSide = 'start' | 'end';
  export type SwipeTier = 'none' | 'short' | 'long';
  export type SwipeActiveTier = 'short' | 'long';
  export type SwipeTone = 'accent' | 'ok' | 'warn' | 'danger' | 'neutral';
  export type SwipeDoor = 'read' | 'two_way' | 'one_way';
  export interface SwipeAction {
    readonly id: string;
    readonly label: string;
    readonly armedLabel?: string;
    readonly icon?: string;
    readonly tone?: SwipeTone;
    readonly door?: SwipeDoor;
  }
  export interface SwipeSideConfig {
    readonly short?: SwipeAction | null;
    readonly long?: SwipeAction | null;
  }
  export interface RowSwipeConfig {
    readonly start?: SwipeSideConfig | null;
    readonly end?: SwipeSideConfig | null;
  }
  export interface RowSwipeCommitDetail {
    readonly row: HTMLElement;
    readonly side: SwipeSide;
    readonly tier: SwipeActiveTier;
    readonly action: SwipeAction;
    readonly inlineDx: number;
    readonly reduced: boolean;
  }
  export interface RowSwipeOptions {
    readonly rowSelector: string;
    readonly surfaceSelector?: string;
    readonly allowSurfaceSelector?: string;
    readonly resolveRow: (row: HTMLElement) => RowSwipeConfig | null | undefined;
    readonly onCommit: (detail: RowSwipeCommitDetail) => void;
    readonly canStart?: (row: HTMLElement, ev: PointerEvent) => boolean;
    readonly shortThresholdPx?: number;
    readonly longThresholdPx?: number;
    readonly hysteresisPx?: number;
    readonly clickSuppressMs?: number;
    readonly signal?: AbortSignal;
  }
  export interface RowSwipeHandle {
    cancel(): void;
    dispose(): void;
  }
  export function computeSwipeLongThreshold(rowWidth?: number, shortPx?: number, hysteresisPx?: number): number;
  export function resolveSwipeTier(inlineDx: number, opts?: Readonly<Record<string, unknown>>): SwipeTier;
  export function attachRowSwipe(container: HTMLElement, opts: RowSwipeOptions): RowSwipeHandle;
}

declare module '@imp/components/sparkline.js' {
  export class ImpSparkline extends HTMLElement { values: readonly number[]; }
  export function defineSparkline(): void;
}

declare module '@imp/components/spinner.js' {
  export class ImpSpinner extends HTMLElement {}
  export function defineSpinner(): void;
}

declare module '@imp/components/stack.js' {
  export class ImpStack extends HTMLElement {}
  export function defineStack(): void;
}

declare module '@imp/components/state_card.js' {
  export class ImpStateCard extends HTMLElement {}
  export function defineStateCard(): void;
}

declare module '@imp/components/table.js' {
  export class ImpTable<T = Record<string, unknown>> extends HTMLElement {
    rows: readonly T[];
  }
  export function defineTable(): void;
}

declare module '@imp/components/tabs.js' {
  export class ImpTabs extends HTMLElement {}
  export function defineTabs(): void;
}

declare module '@imp/components/toast.js' {
  export class ImpToast extends HTMLElement {}
  export function showToast(msg: string, opts?: Record<string, unknown>): void;
}

interface ImpFrameCapabilities {
  readonly capabilities: readonly string[];
  readonly reads?: readonly string[];
  readonly writes?: readonly string[];
  readonly tainted?: boolean;
}

interface ImpFrameTheme {
  readonly id?: string;
  readonly scheme?: 'light' | 'dark';
  readonly colorScheme?: 'light' | 'dark';
  readonly contrast?: 'normal' | 'more';
  readonly density?: number;
  readonly textScale?: number;
  readonly motionScale?: number;
  readonly reducedMotion?: boolean;
  readonly forcedColors?: boolean;
  readonly dir?: 'ltr' | 'rtl';
  readonly tokens?: Readonly<Record<string, string>>;
}

interface ImpFrameToolDecl {
  readonly name: string;
  readonly title?: string;
  readonly description: string;
  readonly door?: 'read' | 'two-way' | 'one-way';
  readonly capabilities?: readonly string[];
  readonly argsSchema?: Readonly<Record<string, unknown>>;
  readonly inputSchema?: Readonly<Record<string, unknown>>;
  readonly idempotent?: boolean;
  readonly readOnlyHint?: boolean;
  readonly destructiveHint?: boolean;
  readonly run?: (args: Record<string, unknown>) => unknown | Promise<unknown>;
}

type ImpFrameStateMethod = 'read' | 'commit' | 'local' | 'probeOp' | 'sub' | 'unsub';

type ImpFrameEnvelope = {
  readonly v: 1;
  readonly type: string;
  readonly [key: string]: unknown;
};

type ImpFrameJsonRpcMessage = {
  readonly jsonrpc: '2.0';
  readonly [key: string]: unknown;
};

/**
 * Frozen `MessageChannel` guest bridge injected by `clients/web/src/frame.rs`.
 * Confirmation stays strictly host-mediated (no guest-initiated confirm API).
 */
interface ImpFrameBridge {
  readonly frameId: string;
  readonly protocol: 'imp' | 'mcp-apps';
  readonly capabilities: ImpFrameCapabilities;
  readonly theme: ImpFrameTheme | null;
  readonly connected: boolean;
  readonly ready: Promise<ImpFrameBridge>;
  send(msg: ImpFrameEnvelope | ImpFrameJsonRpcMessage): boolean;
  notifyReady(): boolean;
  resize(height: number): boolean;
  escapeFocus(dir: 'prev' | 'next' | 'region'): boolean;
  reportError(detail: unknown): boolean;
  dispatch(command: string, args?: Record<string, unknown>): Promise<unknown>;
  state(method: ImpFrameStateMethod, payload?: unknown): Promise<unknown>;
  registerTools(
    decls: readonly ImpFrameToolDecl[],
    state?: Record<string, unknown>,
  ): Promise<unknown>;
  mcpRequest(method: string, params?: unknown): Promise<unknown>;
  mcpNotify(method: string, params?: unknown): boolean;
  onTheme(fn: (theme: ImpFrameTheme) => void): () => void;
  onSync(fn: (event: unknown) => void): () => void;
  onMessage(fn: (msg: ImpFrameEnvelope) => void): () => void;
  onMcp(fn: (msg: ImpFrameJsonRpcMessage) => void): () => void;
}

interface Window {
  readonly impFrame?: ImpFrameBridge;
}
