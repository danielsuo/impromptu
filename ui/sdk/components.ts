/**
 * `@imp/components` — Pure ES2022 UI primitives (`imp-*` custom elements + factories).
 * Strictly pure UI primitives with zero global host assumptions or feature-specific panels.
 */
export {
  createBadge,
  createStatusDot,
  ImpBadge,
  ImpStatusDot,
} from '../components/badge';
export {createBanner, ImpBanner} from '../components/banner';
export {
  createBoard,
  ImpBoard,
  type BoardConfig,
  type BoardLane,
} from '../components/board';
export {createButton, ImpButton} from '../components/button';
export {createCard, ImpCard} from '../components/card';
export {createComposer, ImpComposer} from '../components/composer';
export {
  createConfirmGate,
  ImpConfirmGate,
  openConfirmGate,
  type ConfirmGateConfig,
} from '../components/confirm_gate';
export {createDetailKV, ImpDetailKV} from '../components/detail_kv';
export {
  createDrawerHost,
  type DrawerHost,
  type DrawerHostOptions,
} from '../components/drawer';
export {createFab, ImpFab} from '../components/fab';
export {
  appendInlineMarkdown,
  buildStoreQuery,
  deriveNodeHeadline,
  deriveNodeSubtitle,
  fmtCompact,
  fmtDateTime,
  fmtDurationCompact,
  fmtDurationMs,
  fmtElapsedMs,
  fmtNumber,
  fmtPct,
  fmtProx,
  fmtRate,
  fmtRelTime,
  formatFreshnessAge,
  formatPtDateTime,
  humanizeNodeStatus,
  isPaneBodyVisible,
  deferHiddenPaneRender,
  isSafeHttpUrl,
  kindBadgeLabel,
  type NodeTextShape,
  patchText,
  setAttrIfChanged,
  setDatasetIfChanged,
  shortNodeRef,
  stripInlineMarkdown,
  stripRawNodeId,
} from '../components/format';
export {
  alignFeedItemInScroller,
  captureFeedAnchor,
  createFeed,
  feedAuthorInitials,
  ImpFeed,
  restoreFeedAnchor,
  type FeedAction,
  type FeedChip,
  type FeedConfig,
  type FeedItemConfig,
  type FeedScrollAnchor,
  type FeedVirtualizationStats,
} from '../components/feed';
export {
  createFeedComposer,
  ImpFeedComposer,
  type FeedComposerConfig,
} from '../components/feed_composer';
export {createField, ImpField} from '../components/field';
export {
  applyFilterCompletion,
  createFilterBar,
  evaluateFilterAst,
  evaluateFilterQuery,
  getFilterAutocomplete,
  ImpFilterBar,
  matchFilterValue,
  parseFilterQuery,
  syncSelectValue,
  type FilterAst,
  type FilterBarConfig,
  type FilterBarState,
  type FilterChipOption,
  type FilterEvalAdapter,
  type FilterFacetDef,
  type FilterFacetValueOption,
  type FilterOp,
  type FilterParseResult,
  type FilterSuggestion,
} from '../components/filter_bar';
export {
  createIcon,
  createIconSvg,
  ICON_PATHS,
  ImpIcon,
} from '../components/icon';
export {createItemRow, ImpRow} from '../components/item_row';
export {createList, ImpList, type ListConfig} from '../components/list';
export {createMenu, ImpMenu} from '../components/menu';
export {
  createMessageFeed,
  ImpMessageFeed,
  type MessageFeedConfig,
  type MessageFeedHistoryLabels,
} from '../components/message_feed';
export {
  type CodeTokenKind,
  type CodeTokenSpan,
  normalizeCodeLanguage,
  tokenizeCodeBlock,
} from '../components/highlight_worker';
export {
  bindPostMarkdownInteractions,
  extractPostWatermark,
  isSafePostHref,
  POST_HIGHLIGHT_MAX_CHARS,
  POST_HIGHLIGHT_OFFLOAD_CHARS,
  type PostAttachment,
  type PostAttachmentsOptions,
  type PostHighlightMode,
  type PostMarkdownHandlers,
  type PostMarkdownOptions,
  renderPostAttachments,
  renderPostMarkdown,
} from '../components/post_markdown';
export {
  createPopup,
  dismissTopPopup,
  FEEDBACK_OVERLAY_SELECTOR,
  FEEDBACK_TRIGGER_SELECTOR,
  findFeedbackTriggerAtPoint,
  getOpenPopupStack,
  getTopOpenPopup,
  ImpPopup,
  isFeedbackInteractionTarget,
  isFeedbackOverlayActive,
  MOBILE_SHEET_MAX_WIDTH,
  popupFocusables,
  setPopoverOrigin,
  syncTopLayerToasts,
  TRANSIENT_POPOVER_SELECTOR,
  triggerFeedbackFromBackdropEvent,
} from '../components/popup';
export {
  createProposalBar,
  ImpProposalBar,
  type ProposalBarConfig,
} from '../components/proposal_bar';
export {
  type QuotaRegimeBucketLike,
  type QuotaRegimeGuardrailLike,
  type QuotaRegimeKind,
  type QuotaRegimeModelLike,
  resolveQuotaRegime,
} from '../components/quota_norm';
export {
  COMPONENT_CSS,
  ensureComponentStyles,
  registerPureComponents,
} from '../components/registry';
export {
  createSparkline,
  ImpSparkline,
  type SparklineConfig,
} from '../components/sparkline';
export {
  createKpiStrip,
  createSection,
  createSkeleton,
  createStateCard,
  ImpKpiStrip,
  ImpSection,
  ImpSkeleton,
  ImpStateCard,
} from '../components/state';
export {createStreamLog, ImpStreamLog} from '../components/stream_log';
export {
  createTable,
  ImpTable,
  type TableColumn,
  type TableConfig,
} from '../components/table';
export {createChip, createTabs, ImpTabs} from '../components/tabs';
export {
  createTimeseriesChart,
  ensureTimeseriesChartStyles,
  formatPtTime,
  ImpTimeseriesChart,
  niceAxisMax,
  TIMESERIES_CHART_CSS,
  type TimeseriesBand,
  type TimeseriesBreachContext,
  type TimeseriesBreachFill,
  type TimeseriesChartConfig,
  type TimeseriesFocusContext,
  type TimeseriesFocusEntry,
  type TimeseriesMarker,
  type TimeseriesPoint,
  type TimeseriesSeries,
  type TimeseriesStrokeStyle,
  type TimeseriesThreshold,
  type TimeseriesTooltipData,
  type TimeseriesYMode,
  type TimeseriesYScale,
} from '../components/timeseries_chart';
export {ImpToast, showToast} from '../components/toast';
export {createToolbar, ImpToolbar} from '../components/toolbar';

import {registerPureComponents} from '../components/registry';
registerPureComponents();
