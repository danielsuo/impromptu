/**
 * Self-contained ambient declarations for `surface_verify.rs` bounded `tsc --strict`
 * validation of sandboxed Tier-3 `@imp/*` ESM widgets inside `/widget_frame`
 * (backed by the v2 CORS `/assets/<sha16>/ui/*` importmap from `frame.rs`).
 */

declare module '@imp/sdk' {
  export interface WidgetEnv {
    readonly surfaceId: string;
    readonly widgetId?: string;
    readonly storeId?: string;
    readonly theme: 'light' | 'dark';
    readonly density?: 'compact' | 'default' | 'comfortable';
    readonly capabilities: readonly string[];
  }

  export interface WidgetMountHandle {
    update?: (data: unknown) => void;
    destroy?: () => void;
  }

  export type WidgetMount = (
    root: HTMLElement,
    env: WidgetEnv,
  ) => void | (() => void) | WidgetMountHandle | Promise<void | (() => void) | WidgetMountHandle>;
}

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

interface ImpWidgetBridge {
  readonly theme: 'light' | 'dark';
  readonly density: string;
  readonly surfaceId: string;
  readonly capabilities: readonly string[];
  table(name: string): unknown[];
  getState(): Record<string, unknown>;
  setState(patch: Record<string, unknown>): void;
  onTheme(cb: (theme: 'light' | 'dark', detail?: Record<string, unknown>) => void): () => void;
  onUpdate(cb: (ev: { readonly type: string; readonly tables?: Record<string, unknown[]>; readonly event?: unknown }) => void): () => void;
  action(cmd: string, payload?: unknown): Promise<{ readonly ok: boolean; readonly data?: unknown; readonly error?: string }>;
  confirmOneWay(req: Record<string, unknown>): Promise<{ readonly ok: boolean; readonly data?: unknown; readonly error?: string; readonly cancelled?: boolean }>;
  store(action?: string, params?: Record<string, unknown>): Promise<unknown> | Record<string, unknown[]>;
  callTool(tool: string, args?: unknown, opts?: Record<string, unknown>): Promise<unknown>;
  emit(kind: string, payload?: unknown): void;
  select(sel: { readonly kind: string; readonly id?: string; readonly label?: string; readonly ts?: number }): void;
  getSelection(kind?: string): Record<string, unknown> | null;
  onSelect(cb: (sel: Record<string, unknown>) => void, filter?: string | Record<string, unknown>): () => void;
}

interface Window {
  readonly IMP_WIDGET?: ImpWidgetBridge;
}
