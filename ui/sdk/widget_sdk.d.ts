/**
 * `@imp/sdk` — Shared TypeScript entry contract for Impromptu 1P ESM features
 * and sandboxed `/widget_frame` custom widgets.
 */

/** Selection Bus event payload shared across 1P `@imp/store` and `/widget_frame`. */
export interface SelectionPayload {
  readonly kind: string;
  readonly id: string;
  readonly label?: string;
  readonly surfaceId?: string;
  readonly data?: unknown;
  readonly ts?: number;
}

/** Subscription filter for `onSelect` (`kind` and optional initial `replayLatest`). */
export interface SelectionFilter {
  readonly kind?: string;
  readonly replayLatest?: boolean;
}

/** Environment metadata provided to a mounted widget. */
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
) => void | WidgetMountHandle | Promise<void | WidgetMountHandle>;

export interface SdkManifest {
  readonly modules: readonly [
    '@imp/tokens.css',
    '@imp/components',
    '@imp/motion',
    '@imp/store',
    '@imp/doors',
  ];
}

declare module '@imp/components' {
  export * from './components';
}

declare module '@imp/motion' {
  export * from './motion';
}

declare module '@imp/store' {
  export * from './store';
}

declare module '@imp/doors' {
  export * from './doors';
}
