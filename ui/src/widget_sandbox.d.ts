/**
 * Self-contained ambient declarations for `surface_verify.rs` bounded `tsc --strict`
 * validation of sandboxed Tier-3 `@imp/*` ESM widgets inside `/widget_frame`.
 */

declare module '@imp/tokens.css' {
  export const css: string;
  export const ready: boolean;
  export default css;
}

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

declare module '@imp/components' {
  export type DetailKVPair = [string, string];
  export interface BadgeOptions {
    variant?: 'pill' | 'state';
    state?: 'working' | 'idle' | 'stale' | 'offline' | string;
    className?: string;
    title?: string;
  }
  export interface BannerConfig {
    tone?: 'info' | 'warn' | 'bad' | 'ok';
    title?: string;
    message?: string;
    dismissible?: boolean;
    className?: string;
  }
  export interface ButtonConfig {
    label?: string;
    icon?: string;
    variant?: 'tonal' | 'filled' | 'outlined' | 'ghost' | 'danger' | 'text';
    size?: 'sm' | 'md' | 'lg';
    disabled?: boolean;
    title?: string;
    ariaLabel?: string;
    className?: string;
    onClick?: (ev: MouseEvent) => void;
  }
  export interface CardConfig {
    title?: string;
    subtitle?: string;
    body?: Node | Node[] | string;
    footer?: Node | string;
    actions?: Node | Node[];
    className?: string;
  }
  export interface ListConfig<T = unknown> {
    items: readonly T[];
    getKey: (item: T, index: number) => string;
    renderItem: (item: T, index: number) => Node;
    empty?: string | {state: string; title: string; message?: string};
    loading?: boolean;
    loadingText?: string;
    className?: string;
    ariaLabel?: string;
    gap?: 'none' | 'sm' | 'md';
  }
  export interface TableColumn<T = Record<string, unknown>> {
    key: string;
    label: string;
    numeric?: boolean;
    sortable?: boolean;
    align?: 'left' | 'center' | 'right';
    width?: string;
    value?: (row: T) => string | number | boolean | null | undefined;
    render?: (row: T) => Node | string | number | null | undefined;
  }
  export interface TableConfig<T = Record<string, unknown>> {
    columns: ReadonlyArray<TableColumn<T>>;
    rows: readonly T[];
    getKey?: (row: T, index: number) => string;
    sortKey?: string;
    sortDir?: 'asc' | 'desc';
    onSort?: (key: string, dir: 'asc' | 'desc') => void;
    onRowClick?: (row: T, index: number) => void;
    emptyText?: string;
    caption?: string;
    className?: string;
  }
  export interface BoardLane {
    id: string;
    label: string;
    tone?: 'neutral' | 'working' | 'idle' | 'stale' | 'offline';
  }
  export interface BoardConfig<T = unknown> {
    lanes: readonly BoardLane[];
    items: readonly T[];
    getLane: (item: T) => string;
    getKey?: (item: T, index: number) => string;
    renderItem: (item: T, index: number) => Node;
    emptyLaneText?: string;
    className?: string;
    ariaLabel?: string;
  }
  export interface SparklineConfig {
    values: ReadonlyArray<number | null | undefined>;
    width?: number;
    height?: number;
    tone?: 'accent' | 'ok' | 'warn' | 'bad';
    label?: string;
    unit?: string;
    explain?: string;
    fill?: boolean;
    showMinMax?: boolean;
    className?: string;
  }
  export type TimeseriesStrokeStyle = 'solid' | 'dotted' | 'dashed';
  export type TimeseriesYScale = 'linear' | 'log';
  export type TimeseriesYMode = 'auto' | 'percent';
  export interface TimeseriesPoint {
    tsMs: number;
    value: number | null;
  }
  export interface TimeseriesSeries {
    key: string;
    label: string;
    color?: string;
    strokeStyle?: TimeseriesStrokeStyle;
    strokeWidth?: number;
    fillArea?: boolean;
    fillOpacity?: number;
    values?: readonly (number | null)[];
    points?: readonly TimeseriesPoint[];
    hidden?: boolean;
  }
  export interface TimeseriesBand {
    key?: string;
    startTsMs: number;
    endTsMs: number;
    label?: string;
    tone?: 'bad' | 'warn' | 'accent' | 'ok';
    color?: string;
    capColor?: string;
    minWidthPx?: number;
  }
  export interface TimeseriesThreshold {
    key?: string;
    value: number;
    label?: string;
    color?: string;
    strokeStyle?: TimeseriesStrokeStyle;
    strokeWidth?: number;
  }
  export interface TimeseriesMarker {
    key?: string;
    tsMs: number;
    label?: string;
    color?: string;
    strokeStyle?: TimeseriesStrokeStyle;
  }
  export interface TimeseriesBreachContext {
    tsMs: number;
    value: number;
    ceiling: number;
    index: number;
  }
  export interface TimeseriesBreachFill {
    key: string;
    seriesKey: string;
    ceilingSeriesKey?: string;
    ceilingValues?: readonly (number | null)[];
    ceilingPoints?: readonly TimeseriesPoint[];
    ceilingValue?: number;
    activeIndices?: readonly number[];
    activeMask?: readonly boolean[];
    activePredicate?: (ctx: TimeseriesBreachContext) => boolean;
    tone: 'warn' | 'bad';
    fillColor?: string;
    strokeColor?: string;
    strokeWidth?: number;
    showBreachDots?: boolean;
  }
  export interface TimeseriesFocusEntry {
    key: string;
    label: string;
    color: string;
    value: number | null;
    formatted: string;
  }
  export interface TimeseriesFocusContext {
    index: number;
    tsMs: number | null;
    timeLabel: string;
    entries: readonly TimeseriesFocusEntry[];
  }
  export interface TimeseriesTooltipData {
    title?: string;
    lines?: readonly string[];
  }
  export interface TimeseriesChartConfig {
    series: readonly TimeseriesSeries[];
    xLabels?: readonly string[];
    xDomain?: {minTs: number; maxTs: number};
    yUnit?: string;
    yMode?: TimeseriesYMode;
    yScale?: TimeseriesYScale;
    yMin?: number;
    yMax?: number;
    yFmt?: (v: number) => string;
    splitDropThreshold?: number;
    bands?: readonly TimeseriesBand[];
    thresholds?: readonly TimeseriesThreshold[];
    markers?: readonly TimeseriesMarker[];
    breachFills?: readonly TimeseriesBreachFill[];
    height?: number;
    emptyText?: string;
    ariaLabel?: string;
    syncGroup?: string;
    formatTime?: (tsMs: number) => string;
    formatTooltip?: (ctx: TimeseriesFocusContext) => TimeseriesTooltipData;
    onPointFocus?: (ctx: TimeseriesFocusContext | null) => void;
    className?: string;
  }
  export interface FilterChipOption {
    id: string;
    label: string;
  }
  export interface ConfirmGateConfig {
    title: string;
    summary: string;
    target?: string;
    actionLabel?: string;
    cancelLabel?: string;
    tone?: 'warn' | 'bad';
    capabilities?: readonly string[];
    details?: DetailKVPair[];
    open?: boolean;
    onConfirm?: () => void | Promise<void>;
    onCancel?: () => void;
  }
  export interface ProposalBarConfig {
    title: string;
    author?: string;
    tier?: string;
    capabilities?: readonly string[];
    onKeep?: () => void;
    onPin?: () => void;
    onRefine?: () => void;
    onUndo?: () => void;
    onSaveSkill?: () => void;
  }

  export function createBadge(text: unknown, opts?: BadgeOptions): HTMLElement;
  export function createStatusDot(state?: string): HTMLElement;
  export function createBanner(cfg: BannerConfig): HTMLElement;
  export function createBoard<T = unknown>(cfg: BoardConfig<T>): HTMLElement & {config: BoardConfig<T>; items: readonly T[]};
  export function createButton(cfg: ButtonConfig): HTMLElement;
  export function createCard(cfg: CardConfig): HTMLElement;
  export function createConfirmGate(cfg: ConfirmGateConfig): HTMLElement & {open(): void; close(): void};
  export function openConfirmGate(cfg: Omit<ConfirmGateConfig, 'open' | 'onConfirm' | 'onCancel'>): Promise<boolean>;
  export function createDetailKV(pairs: DetailKVPair[]): HTMLElement;
  export type FilterOp = ':' | '=' | '!=' | '=~' | '!~' | '>' | '<' | '>=' | '<=';

  export type FilterAst =
    | {kind: 'and' | 'or'; children: FilterAst[]}
    | {kind: 'not'; child: FilterAst}
    | {kind: 'term'; value: string; quoted?: boolean}
    | {kind: 'facet'; key: string; op: FilterOp; value: string; quoted?: boolean};

  export interface FilterFacetDef {
    key: string;
    label?: string;
    aliases?: readonly string[];
    description?: string;
    defaultOp?: FilterOp;
    values?: ReadonlyArray<string | {value: string; label?: string; description?: string}>;
  }

  export interface FilterSuggestion {
    id: string;
    kind: 'facet-key' | 'facet-value' | 'operator' | 'group' | 'sort';
    insertText: string;
    label: string;
    description?: string;
    keepOpen?: boolean;
  }

  export interface FilterBarState {
    query: string;
    ast: FilterAst | null;
    selectedChips: string[];
    sortId: string;
    groupId: string;
  }

  export interface FilterBarConfig {
    query?: string;
    placeholder?: string;
    chips?: ReadonlyArray<{id: string; label: string}>;
    selectedChips?: readonly string[];
    sortOptions?: ReadonlyArray<{id: string; label: string}>;
    sortId?: string;
    groupOptions?: ReadonlyArray<{id: string; label: string}>;
    groupId?: string;
    facets?: readonly FilterFacetDef[];
    enableOperators?: boolean;
    enableAutocomplete?: boolean;
    suggestions?: (raw: string, cursor: number, cfg: FilterBarConfig) => readonly FilterSuggestion[];
    resultCount?: number;
    onChange: (state: FilterBarState) => void;
    onReset?: () => void;
    className?: string;
  }

  export function parseFilterQuery(raw: string, facets?: readonly FilterFacetDef[]): {
    ast: FilterAst | null;
    directiveGroup?: string;
    directiveSort?: string;
    errors: string[];
  };
  export function evaluateFilterAst<T>(ast: FilterAst | null, item: T, adapter: {
    text: (item: T) => string;
    facet?: (item: T, key: string, op: FilterOp, value: string) => boolean;
    facets?: (item: T) => Record<string, string | number | boolean | ReadonlyArray<string | number> | null | undefined>;
  }): boolean;
  export function evaluateFilterQuery<T>(raw: string, item: T, adapter: {
    text: (item: T) => string;
    facet?: (item: T, key: string, op: FilterOp, value: string) => boolean;
    facets?: (item: T) => Record<string, string | number | boolean | ReadonlyArray<string | number> | null | undefined>;
  }, facets?: readonly FilterFacetDef[]): boolean;
  export function matchFilterValue(candidate: unknown, op: FilterOp, target: string): boolean;
  export function getFilterAutocomplete(raw: string, cursor: number, cfg: FilterBarConfig): FilterSuggestion[];
  export function applyFilterCompletion(raw: string, cursor: number, suggestion: FilterSuggestion): {value: string; cursor: number};
  export function createFilterBar(cfg: FilterBarConfig): HTMLElement & {config: FilterBarConfig; readonly state: FilterBarState};
  export function createIcon(name: string, size?: number): HTMLElement;
  export function createItemRow(cfg: {title?: string; subtitle?: string; meta?: string; selected?: boolean; leading?: Node; trailing?: Node; tags?: Node[]; onClick?: () => void}): HTMLElement;
  export interface FeedChip {
    label: string;
    title?: string;
    ariaLabel?: string;
    tone?: 'neutral' | 'accent' | 'ok' | 'warn' | 'bad';
    className?: string;
    onClick?: (ev: MouseEvent) => void;
  }
  export interface FeedAction {
    id?: string;
    label: string;
    icon?: string;
    title?: string;
    ariaLabel?: string;
    tone?: 'neutral' | 'accent' | 'danger';
    className?: string;
    onClick: (ev: MouseEvent) => void;
  }
  export interface FeedItemConfig {
    key: string;
    author: string;
    avatarText?: string;
    avatarKind?: 'human' | 'agent';
    role?: string;
    timestampText?: string;
    timestampTitle?: string;
    headerTitle?: string;
    onAuthorClick?: (ev: MouseEvent) => void;
    chips?: readonly FeedChip[];
    title?: string;
    body?: Node | string | null;
    bodyClassName?: string;
    attachments?: Node | null;
    actions?: readonly FeedAction[];
    replyCount?: number;
    unreadReplyCount?: number;
    replyLabel?: string;
    replyMeta?: string;
    replyPreview?: Node | string | null;
    onReplyClick?: (ev: MouseEvent) => void;
    footer?: Node | null;
    trailing?: Node | null;
    grouped?: boolean;
    hasNextGrouped?: boolean;
    selected?: boolean;
    unread?: boolean;
    unreadTitle?: string;
    mentioned?: boolean;
    optimistic?: boolean;
    dividerBefore?: string | null;
    className?: string;
    dataset?: Record<string, string>;
    signature?: string;
    onClick?: (ev: MouseEvent) => void;
  }
  export interface FeedConfig {
    items: readonly FeedItemConfig[];
    empty?: string | {state: string; title: string; message?: string} | null;
    loading?: boolean;
    loadingText?: string;
    className?: string;
    ariaLabel?: string;
    stickToBottom?: boolean;
    unreadDividerBeforeKey?: string | null;
    unreadDividerLabel?: string;
  }
  export interface MessageFeedConfig {
    items: readonly FeedItemConfig[];
    header?: Node | null;
    leading?: Node | null;
    trailing?: Node | null;
    banner?: Node | null;
    empty?: string | {state: string; title: string; message?: string} | null;
    loading?: boolean;
    loadingText?: string;
    unreadDividerBeforeKey?: string | null;
    unreadDividerLabel?: string;
    hasMore?: boolean;
    loadingOlder?: boolean;
    onLoadOlder?: () => boolean | void | Promise<boolean | void>;
    autoFill?: boolean;
    eagerLoadThresholdPx?: number;
    pullToRefresh?: boolean | Record<string, unknown>;
    refreshKey?: string;
    onRefresh?: () => void | Promise<void>;
    stickToBottom?: boolean;
    jumpThresholdPx?: number;
    jumpToLatestLabel?: string;
    composer?: Record<string, unknown> | HTMLElement | null;
    composerPlacement?: 'bottom' | 'top';
    className?: string;
    feedClass?: string;
    ariaLabel?: string;
  }
  export interface PostAttachment {
    id: string;
    filename: string;
    url: string;
    mimeType?: string;
    isImage?: boolean;
  }
  export interface PostMarkdownOptions {
    onChannelClick?: (channel: string, ev: MouseEvent) => void;
    onMentionClick?: (mention: string, ev: MouseEvent) => void;
    onAuxClick?: (artifactId: string, ev: MouseEvent) => void;
    onBlobClick?: (blobSha: string, ev: MouseEvent) => void;
    onCopyCode?: (code: string, language: string) => void;
    normalizeChannel?: (raw: string) => string;
    isSafeHref?: (raw: string) => boolean;
    collapsibleWatermark?: boolean;
    codeCopyButton?: boolean;
    collapseAfterLines?: number;
    collapseAfterChars?: number;
    className?: string;
  }
  export function createFeed(cfg: FeedConfig): HTMLElement & {config: FeedConfig; items: readonly FeedItemConfig[]};
  export function createMessageFeed(cfg: MessageFeedConfig): HTMLElement & {config: MessageFeedConfig; setItems: (items: readonly FeedItemConfig[]) => void};
  export function renderPostMarkdown(text: string, opts?: PostMarkdownOptions): HTMLElement;
  export function renderPostAttachments(attachments: readonly PostAttachment[]): HTMLElement | null;
  export function createList<T = unknown>(cfg: ListConfig<T>): HTMLElement & {config: ListConfig<T>; items: readonly T[]};
  export function createProposalBar(cfg: ProposalBarConfig): HTMLElement;
  export function createSparkline(cfg: SparklineConfig): HTMLElement & {config: SparklineConfig; values: ReadonlyArray<number | null | undefined>};
  export function createStateCard(cfg: {state: string; title: string; message?: string}): HTMLElement;
  export function createStreamLog(cfg?: {lines?: string[]}): HTMLElement;
  export function createTable<T = Record<string, unknown>>(cfg: TableConfig<T>): HTMLElement & {config: TableConfig<T>; rows: readonly T[]};
  export function createTabs(cfg: {tabs: ReadonlyArray<{id: string; label: string}>; activeId?: string; onChange?: (id: string) => void}): HTMLElement;
  export function createTimeseriesChart(cfg: TimeseriesChartConfig): HTMLElement & {config: TimeseriesChartConfig};
  export function formatPtTime(tsMs: number): string;
  export function niceAxisMax(rawMax: number): number;
  export function createChip(cfg: {label: string; pressed?: boolean; onClick?: () => void}): HTMLElement;
  export function createToolbar(cfg?: {className?: string}): HTMLElement;
  export function showToast(text: string, level?: 'info' | 'ok' | 'warn' | 'err', durationMs?: number): void;
  export function registerPureComponents(): void;
}

declare module '@imp/motion' {
  export function prefersReducedMotion(): boolean;
  export function animateEnter(el: Element, preset?: string, opts?: Record<string, unknown>): unknown;
  export function animateDismiss(el: Element, preset?: string, onComplete?: () => void, opts?: Record<string, unknown>): unknown;
  export function animateFlip(elements: Iterable<Element>, mutate: () => void, opts?: Record<string, unknown>): Promise<void>;
  export function animateIconAction(el: Element, kind: string, opts?: Record<string, unknown>): unknown;
  export function attachSlidingIndicator(opts: Record<string, unknown>): {destroy(): void};
  export function attachSwipePager(opts: Record<string, unknown>): {destroy(): void};
  export function attachPullToRefresh(opts: Record<string, unknown>): {destroy(): void};
  export type ConstructionStage = 'shell' | 'skeleton' | 'controls' | 'live';
  export type ConstructionDoorKind = 'two-way' | 'one-way';
  export function isConstructionModeEnabled(): boolean;
  export function setConstructionModeEnabled(enabled: boolean, opts?: {persistLocal?: boolean}): boolean;
  export function shouldAnimateConstruction(target?: Element | null): boolean;
  export function animateConstructionStage(
    el: HTMLElement | null | undefined,
    stage: ConstructionStage,
    opts?: {durationMs?: number; delayMs?: number; door?: ConstructionDoorKind; crossFade?: boolean},
  ): Promise<{finished: boolean; cancelled: boolean}>;
  export function animateConstructionFlip(
    elements: HTMLElement | readonly HTMLElement[],
    mutate: () => void,
    opts?: Record<string, unknown>,
  ): Promise<{finished: boolean; cancelled: boolean}>;
  export function reconcileConstructionTree<T extends HTMLElement = HTMLElement>(
    parent: HTMLElement,
    items: ReadonlyArray<{
      key: string;
      create: () => T;
      update?: (el: T, isNew: boolean) => void;
      stage?: ConstructionStage;
      door?: ConstructionDoorKind;
      delayMs?: number;
      onEnter?: (el: T) => void;
    }>,
    opts?: {defaultStage?: ConstructionStage; staggerMs?: number; maxStaggerItems?: number; animate?: boolean; door?: ConstructionDoorKind},
  ): {elements: HTMLElement[]; inserted: HTMLElement[]; retained: HTMLElement[]; removed: HTMLElement[]};
}

declare module '@imp/doors' {
  export type DoorClass = 'two-way' | 'one-way';
  export type Capability = 'store.read' | 'store.write' | 'agent.spawn' | 'shell' | (string & {});
  export interface CapabilityManifest {
    reads?: readonly string[];
    capabilities: readonly Capability[];
    tainted?: boolean;
  }
  export interface OneWayConfirmRequest {
    title: string;
    summary: string;
    target?: string;
    actionLabel?: string;
    cancelLabel?: string;
    tone?: 'warn' | 'bad';
    capabilities?: readonly Capability[];
    details?: Array<[string, string]>;
  }
  export interface TwoWayActionDescriptor<TArgs = void, TResult = unknown> {
    id: string;
    label: string;
    door: 'two-way';
    capabilities?: readonly Capability[];
    run: (args: TArgs) => Promise<TResult> | TResult;
    undo?: (result: TResult, args: TArgs) => Promise<void> | void;
  }
  export interface OneWayActionDescriptor<TArgs = void, TResult = unknown> {
    id: string;
    label: string;
    door: 'one-way';
    capabilities?: readonly Capability[];
    confirm: OneWayConfirmRequest | ((args: TArgs) => OneWayConfirmRequest);
    run: (args: TArgs) => Promise<TResult> | TResult;
  }
  export type ActionDescriptor<TArgs = void, TResult = unknown> =
    | TwoWayActionDescriptor<TArgs, TResult>
    | OneWayActionDescriptor<TArgs, TResult>;
  export type DoorActionResult<TResult = unknown> =
    | {ok: true; door: DoorClass; value: TResult; undo?: () => Promise<void>}
    | {ok: false; door: 'one-way'; cancelled: true};

  export function TwoWay<TArgs = void, TResult = unknown>(spec: Omit<TwoWayActionDescriptor<TArgs, TResult>, 'door'>): TwoWayActionDescriptor<TArgs, TResult>;
  export function OneWay<TArgs = void, TResult = unknown>(spec: Omit<OneWayActionDescriptor<TArgs, TResult>, 'door'>): OneWayActionDescriptor<TArgs, TResult>;
  export function isReadOnlyCapability(cap: Capability): boolean;
  export function clampTaintedManifest(manifest: CapabilityManifest): CapabilityManifest;
  export function can(capability: Capability, manifest?: CapabilityManifest | null): boolean;
  export function confirmOneWay(req: OneWayConfirmRequest): Promise<boolean>;
  export function propose<TArgs = void, TResult = unknown>(
    desc: ActionDescriptor<TArgs, TResult>,
    args: TArgs,
    manifest?: CapabilityManifest | null,
  ): Promise<DoorActionResult<TResult>>;
}

declare module '@imp/store' {
  import type {DoorClass, OneWayConfirmRequest} from '@imp/doors';
  export type SqlVal =
    | 'Null'
    | {Text: string}
    | {Int: number}
    | {Real: number}
    | {Bool: boolean}
    | {Blob: number[]}
    | {Json: unknown};
  export type SqlValInput = SqlVal | string | number | boolean;
  export interface StoreFilter {
    nodeId?: string;
    kind?: string;
    owner?: string;
    limit?: number;
    table?: string;
    pk?: SqlValInput | null;
    where?: Record<string, SqlValInput | null>;
    eventsSince?: number;
    storeId?: string;
  }
  export type StoreReadRequest =
    | {Node: {id: string}}
    | {Nodes: {owner?: string | null; kind?: string | null; limit?: number | null}}
    | {Edges: {src?: string | null; dst?: string | null}}
    | {EventsSince: {since_seq: number; limit?: number | null}}
    | 'HeadSeq'
    | {TableGet: {table: string; pk: SqlVal}}
    | {TableQuery: {table: string; query: Record<string, unknown>}};
  export type CommitOp = Record<string, unknown>;
  export type Precondition = Record<string, unknown>;
  export interface CommitOptions {
    storeId?: string;
    preconditions?: readonly Precondition[];
    door?: DoorClass;
    confirm?: OneWayConfirmRequest;
  }
  export interface CommitResult {
    ok: boolean;
    seq?: number;
    cancelled?: boolean;
    door: DoorClass;
    raw?: unknown;
  }
  export interface WidgetActionTarget {
    readonly plugin: string;
    readonly kind: string;
  }
  export interface WidgetActionOptions {
    readonly target?: WidgetActionTarget;
    readonly door?: DoorClass;
    readonly confirm?: OneWayConfirmRequest;
  }
  export interface WidgetActionResult<T = unknown> {
    readonly ok: boolean;
    readonly data?: T;
    readonly error?: string;
    readonly cancelled?: boolean;
    readonly door: DoorClass;
    readonly raw?: unknown;
  }
  export interface SelectionPayload {
    readonly kind: string;
    readonly id: string;
    readonly label?: string;
    readonly surfaceId?: string;
    readonly data?: unknown;
    readonly ts?: number;
  }
  export interface SelectionFilter {
    readonly kind?: string;
    readonly replayLatest?: boolean;
  }
  export interface CallToolTarget {
    readonly plugin: string;
    readonly kind: string;
  }
  export interface CallToolOptions {
    readonly target?: CallToolTarget;
    readonly door?: DoorClass;
    readonly confirm?: OneWayConfirmRequest;
    readonly storeId?: string;
  }
  export interface CallToolResult<T = unknown> {
    readonly ok: boolean;
    readonly tool: string;
    readonly data?: T;
    readonly error?: string;
    readonly cancelled?: boolean;
    readonly door: DoorClass;
    readonly raw?: unknown;
  }
  export function toSqlVal(v: SqlValInput | null): SqlVal;
  export function read(filter: StoreReadRequest | StoreFilter, storeId?: string): Promise<unknown>;
  export function commit(ops: CommitOp | readonly CommitOp[], opts?: CommitOptions): Promise<CommitResult>;
  export function widgetAction<T = unknown>(
    action: string,
    payload?: unknown,
    opts?: WidgetActionOptions,
  ): Promise<WidgetActionResult<T>>;
  export function callTool<T = unknown>(
    tool: string,
    args?: unknown,
    opts?: CallToolOptions,
  ): Promise<CallToolResult<T>>;
  export function subscribe(filter: StoreReadRequest | StoreFilter, cb: (data: unknown) => void, storeId?: string): () => void;
  export function getState(): Record<string, unknown>;
  export function setState(patch: Record<string, unknown>): void;
  export function onTheme(cb: (theme: 'light' | 'dark') => void): () => void;
  export function select(
    kindOrSel: SelectionPayload | string,
    id?: string,
    extra?: Omit<SelectionPayload, 'kind' | 'id'>,
  ): void;
  export function getSelection(kind?: string): SelectionPayload | null;
  export function onSelect(
    cb: (sel: SelectionPayload) => void,
    filter?: SelectionFilter | string,
  ): () => void;
}
