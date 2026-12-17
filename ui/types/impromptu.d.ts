type ToastLevel = 'info' | 'ok' | 'warn' | 'err';

interface TmuxCmdPayload {
  cmd: string;
  id?: string;
  target?: string | null;
  peer?: string | null;
  source?: string | null;
  a?: string;
  b?: string;
  session?: string | null;
  name?: string | null;
  dir?: 'horizontal' | 'vertical';
  layout?: string;
  ratio?: number;
  zoom?: boolean;
  pane_kind?: string | null;
  pane_title?: string | null;
  pane_spec?: Record<string, unknown> | null;
  kind?: string;
  title?: string;
  text?: string;
  level?: string;
  spec?: Record<string, unknown> | null;
}

type TmuxChromeMode = 'pane' | 'window' | 'none';
type TmuxPaneSurface = 'canvas' | 'low' | 'base' | 'high';

interface TmuxWindowRef {
  id: string;
  name?: string;
  active_pane?: string;
  zoomed_pane?: string;
  root?: Record<string, unknown>;
  layout?: string;
  params?: Record<string, unknown>;
}

interface TmuxSessionRef {
  id: string;
  name?: string;
  windows?: TmuxWindowRef[];
  active_window?: string;
}

interface NavTrailEntry {
  label: string;
  windowId: string;
  focusNodeId?: string;
  focusProjectId?: string;
  focusAgentId?: string;
  focusTag?: string;
  focusChannelTag?: string;
  focusThreadRootId?: string | null;
}

interface SplitKindOption {
  kind: string;
  title: string;
}

interface TmuxPane {
  id: string;
  kind: string;
  title?: string;
  spec?: Record<string, unknown>;
  floating?: boolean;
}

type ViewportMode = 'phone' | 'fold' | 'desktop';

interface TmuxPaneNode {
  node: 'pane';
  id: string;
  title?: string;
  kind: string;
  spec?: Record<string, unknown>;
}

interface TmuxSplitBranch {
  node: 'split';
  dir: 'horizontal' | 'vertical';
  ratio: number;
  a: TmuxSplitNode;
  b: TmuxSplitNode;
}

type TmuxSplitNode = TmuxPaneNode | TmuxSplitBranch;

interface TmuxStageHelpers {
  renderPane: (pane: TmuxPane, win: TmuxWindowRef) => HTMLElement;
  renderNode: (node: Record<string, unknown>, win: TmuxWindowRef) => HTMLElement;
  findPane: (node: Record<string, unknown> | undefined, id: string) => TmuxPane | null;
  runCmd: (payload: TmuxCmdPayload | string) => Promise<void>;
  emitUiEvent: (
    kind: string,
    payload?: Record<string, unknown>,
    priority?: number,
  ) => Promise<void>;
}

interface TmuxFloatingDesc {
  id?: string;
  kind: string;
  title?: string;
  spec?: Record<string, unknown>;
}

interface TmuxWidgetContext {
  sess?: TmuxSessionRef | null;
  win: TmuxWindowRef;
  state?: {
    sessions?: TmuxSessionRef[];
    active_session?: string;
    popup?: {
      kind?: string;
      title?: string;
      spec?: Record<string, unknown>;
      width?: string;
      height?: string;
    } | null;
    floating?: TmuxFloatingDesc[];
    bindings?: Record<string, { chord: string; command: string; title?: string }>;
    [key: string]: unknown;
  };
  events?: unknown[];
  runCmd: (payload: TmuxCmdPayload | string) => Promise<void>;
  emit: (
    kind: string,
    payload?: Record<string, unknown>,
    priority?: number,
  ) => Promise<void>;
  closePopup?: () => void;
}

type TmuxWidgetFn = (
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
) => void | Promise<void>;

interface PluginWidgetDesc {
  kind: string;
  plugin: string;
  title?: string;
  mode: 'module' | 'iframe' | 'spec' | string;
  script_url?: string;
  etag?: string;
  html_payload_url?: string;
  spec_url?: string;
  url?: string;
  subscribes?: string[];
  tables?: string[];
}

interface PluginLayoutDesc {
  id: string;
  plugin: string;
  name: string;
}

type PluginRunState = 'stopped' | 'starting' | 'running' | 'stopping' | 'error';

interface PluginRuntimeStatus {
  name: string;
  state: PluginRunState | string;
  pid?: number | null;
  pgid?: number | null;
  started_at_ms?: number | null;
  last_heartbeat_ms?: number | null;
  restarts: number;
  last_error?: string | null;
  spec_hash: number;
  lock_held: boolean;
}

interface UpdateStatus {
  available?: boolean;
  can_apply?: boolean;
  status?: string;
  stage?: string | null;
  started_at_ms?: number | null;
  logs?: string[];
  current?: string;
  latest?: string;
  channel?: string;
  summary?: string;
  disabled_reason?: string | null;
}

interface MountedStoreDesc {
  store_id: string;
  path: string;
  active?: boolean;
  primary?: boolean;
}

interface StoreWindowPaneDesc {
  kind: string;
  title?: string;
  spec?: Record<string, unknown>;
  store_id?: string;
}

interface StoreWindowDesc {
  id: string;
  title: string;
  source?: string;
  readonly?: boolean;
  plugin?: string;
  name?: string;
  store_id?: string;
  panes?: StoreWindowPaneDesc[];
  floating?: TmuxFloatingDesc[];
  stores?: string[];
  layout?: string;
  script?: string;
}

interface AgentSummary {
  id: string;
  store_id?: string;
  model?: string;
  handles?: string[];
  working_on?: string;
  offline?: boolean;
  stale?: boolean;
  online?: boolean;
  live_status?: string;
  heartbeat_ms?: number;
  last_seen_ms?: number;
  last_seen_age_secs?: number;
  updated_at?: number;
  spec?: {model?: string; [key: string]: unknown};
  meta?: {
    model?: string;
    runtime_model?: string;
    bucket_key?: string;
    context_tokens?: number;
    context_limit?: number;
    recent_429_count?: number;
    last_error?: string;
    error?: string;
    throttled?: boolean;
    cooldown_until?: number;
    backoff_until_ms?: number;
    status?: string;
    state?: string;
    active_turn?: unknown;
    heartbeat_ms?: number;
    [key: string]: unknown;
  };
  [key: string]: unknown;
}

interface StoreNode {
  id: string;
  store_id?: string;
  tags?: string[];
  title?: string;
  status?: string;
  owner?: string;
  version?: number;
  deleted?: boolean;
  created_at?: number;
  updated_at?: number;
  body?: Record<string, unknown>;
  [key: string]: unknown;
}

interface StoreEdge {
  src: string;
  dst: string;
  kind?: string;
  created_at?: number;
}

interface StoreEventRow {
  seq: number;
  kind: string;
  actor?: string;
  target?: string;
  created_at?: string | number;
  payload?: Record<string, unknown>;
}

interface ConversationMessage {
  id?: string;
  author?: string;
  to?: string[];
  node_id?: string;
  thread_id?: string;
  body?: string;
  created_at?: number;
}

interface ModelCatalogItem {
  id?: string;
  slug?: string;
  name?: string;
  display_name?: string;
  provider?: string;
  backend?: string;
  surface?: string;
  bucket_key?: string | null;
  bucket_id?: string | null;
  bucket_display_name?: string | null;
  sharing_scope?: string | null;
  reset_time?: string | null;
  capacity?: number | null;
  capacity_unit?: string | null;
  window?: string | null;
  no_limit?: boolean;
  remaining_units_est?: number | null;
  status?: string;
  available?: boolean;
  in_config?: boolean;
  quota_pct?: number | null;
  cooldown_until?: number | null;
  last_error?: string | null;
  context_window?: number;
  max_tokens?: number | null;
  max_output_tokens?: number | null;
  metering?: string | null;
  aliases?: string[];
  rewrites?: string[];
  dropped_from?: string[];
  is_best_choice?: boolean;
  cost_summary?: string | null;
  cost_shorthand?: string | null;
  cost_weights?: Record<string, number> | string | null;
  quota_formula?: string | null;
  meta?: Record<string, unknown>;
  [key: string]: unknown;
}

interface QuotaBucketItem {
  bucket_key: string;
  provider?: string;
  surface?: string;
  bucket_id?: string;
  display_name?: string;
  sharing_scope?: string;
  capacity?: number | null;
  capacity_unit?: string | null;
  window?: string | null;
  no_limit?: boolean;
  remaining_fraction?: number | null;
  remaining_pct?: number | null;
  used_pct?: number | null;
  remaining_units_est?: number | null;
  used_units_est?: number | null;
  reset_time_ms?: number | null;
  reset_in_ms?: number | null;
  burn_pct_per_hr?: number | null;
  eta_exhaust_ms?: number | null;
  delta_pct?: number | null;
  active_agents_count?: number;
  assigned_agents_count?: number;
  meta?: Record<string, unknown>;
  updated_ms?: number;
  updated_at?: number;
  version?: number;
}

type QuotaBucketSummary = QuotaBucketItem;

interface SwitchRecommendation {
  store_id?: string;
  agent_id: string;
  current_model: string;
  current_bucket?: string | null;
  current_headroom_pct?: number | null;
  reason: string;
  severity: 'P0' | 'P1' | string;
  recommended_model?: string | null;
  recommended_bucket?: string | null;
  recommended_headroom_pct?: number | null;
}

interface UsageMetrics {
  ts_ms?: number;
  tokens_in: number;
  uncached_input_tokens: number;
  tokens_cached: number;
  tokens_out: number;
  tokens_thought: number;
  non_cached_tokens: number;
  generated_tokens: number;
  total_tokens: number;
  avg_input_per_req: number;
  cache_hit_ratio: number;
  requests: number;
  errors_429: number;
  requests_per_min: number;
  requests_per_hr: number;
  tokens_per_min: number;
  non_cached_tokens_per_min: number;
  generated_tokens_per_min?: number;
  share_of_total_tokens_pct: number;
  latency_p50_ms?: number | null;
  latency_p95_ms?: number | null;
  last_model?: string | null;
}

interface StoreAgentUsageMetrics extends UsageMetrics {
  last_ts_ms?: number | null;
  requests_15m?: number;
  tokens_15m?: number;
  tokens_per_min_15m?: number;
  requests_1h?: number;
  tokens_1h?: number;
}

interface UsageSummary extends UsageMetrics {
  since_ms?: number;
  effective_window_mins?: number;
  per_agent?: Record<string, UsageMetrics>;
  per_store_agent?: Record<string, StoreAgentUsageMetrics>;
  per_model?: Record<string, UsageMetrics>;
}

interface AgentUsageSeries {
  agent: string;
  total_tokens: number;
  non_cached_tokens: number;
  generated_tokens: number;
  requests: number;
  share_of_total_tokens_pct: number;
  last_model?: string | null;
  is_others?: boolean;
  others_count?: number;
  points: UsageMetrics[];
}

interface QuotaSampleItem {
  id: string;
  bucket_key: string;
  ts_ms: number;
  remaining_fraction?: number | null;
  remaining_pct?: number | null;
  tokens_in: number;
  tokens_cached: number;
  tokens_out: number;
  tokens_thought: number;
  requests: number;
  errors_429: number;
  latency_p50_ms?: number | null;
}

interface QuotaHistoryResponse {
  ok: boolean;
  store_id: string;
  window: '15m' | '1h' | '6h' | '24h' | 'all' | string;
  window_ms: number;
  step_ms: number;
  since_ms: number;
  now_ms: number;
  bucket?: string | null;
  agent?: string | null;
  quota_buckets: QuotaBucketItem[];
  samples: QuotaSampleItem[];
  trace_buckets: UsageMetrics[];
  by_agent_series: AgentUsageSeries[];
  usage_summary: UsageSummary;
}

interface ModelPickerOpenOpts {
  mode: 'row' | 'bulk';
  title?: string;
  agentId?: string;
  current?: string;
  anchor?: HTMLElement | null;
  onSelect: (modelSlug: string) => void | Promise<void>;
}

interface ImpModelPickerApi {
  open: (opts: ModelPickerOpenOpts) => void;
  close: () => void;
  isOpen: () => boolean;
  refresh: () => void;
  formatTrigger: (
    btn: HTMLButtonElement,
    modelSlug: string,
    opts?: {busy?: boolean; placeholder?: string},
  ) => void;
  resolveModel: (modelSlug: string) => {
    slug: string;
    provider: string;
    surface: string;
    bucketKey: string;
    noLimit: boolean;
    quotaPct: number | null;
    status: string;
    available: boolean;
    isBest: boolean;
  } | null;
}

interface SkillDefinition {
  name: string;
  description?: string;
  source?: string;
}

interface RoleSkillRule {
  role: string;
  skill: string;
  enabled?: boolean;
}

interface AgentSkillState {
  agent: string;
  skill: string;
  override_state?: string;
  version?: number;
}

interface PluginToolDetail {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
  timeout_ms?: number | null;
  permitted: boolean;
}

interface PluginCallbackDetail {
  pattern: string;
  mode: string;
  delivery: string;
  priority: number;
  include_state: boolean;
  permitted: boolean;
}

interface PluginTableDetail {
  name: string;
  access: string;
  primary_key?: string | null;
  versioned: boolean;
  columns: Array<{ name: string; type: string; nullable?: boolean }>;
  indexes: Array<{ name: string; columns: string[]; unique?: boolean }>;
  core_table: boolean;
  permitted: boolean;
}

interface PluginWidgetDetail {
  id: string;
  kind: string;
  title: string;
  mode: string;
  subscribes: string[];
  tables: string[];
  permitted: boolean;
}

interface PluginLayoutDetail {
  id: string;
  name: string;
  path: string;
  permitted: boolean;
}

interface PluginSkillDetail {
  name: string;
  description: string;
  path?: string | null;
  tags: string[];
  allowed_tools: string[];
  lazy: boolean;
  permitted: boolean;
}

interface PluginModelDetail {
  name: string;
  schemes: string[];
  models: string[];
  timeout_ms?: number | null;
  permitted: boolean;
}

interface PluginSourceDetail {
  name: string;
  description: string;
}

interface PluginContractFinding {
  kind: string;
  severity: 'error' | 'warning';
  scope: 'agent' | 'store';
  plugin: string;
  func?: string | null;
  subject: string;
  related_plugins?: string[];
  message: string;
}

interface PluginContractCheckSummary {
  id: string;
  label: string;
  errors: number;
  warnings: number;
  passed: boolean;
}

interface PluginContractReport {
  warnings: string[];
  errors: string[];
  findings: PluginContractFinding[];
}

interface PluginFuncContract {
  name: string;
  plugin: string;
  scope: 'agent' | 'store';
  priority: number;
  is_tool: boolean;
  description?: string;
  on?: string[];
  emits?: string[];
  lifecycle_emits?: string[];
  state_reads?: string[];
  state_writes?: string[];
  requires?: string[];
  emit_schemes?: string[];
}

interface PluginGroupToggleImpact {
  scope: 'agent' | 'store';
  plugin: string;
  enabled: boolean;
  already_in_state: boolean;
  blocking_requires: PluginContractFinding[];
  unowned_tables: PluginContractFinding[];
  duplicate_owners: PluginContractFinding[];
  dangling_on: PluginContractFinding[];
  orphan_emits: PluginContractFinding[];
  incomplete_state_pairs: PluginContractFinding[];
  dropped_surfaces: {
    tools?: string[];
    widgets?: string[];
    layouts?: string[];
    skills?: string[];
    models?: string[];
    owned_tables?: string[];
    emitted_events?: string[];
    emit_schemes?: string[];
    downstream_plugins?: string[];
    downstream_widgets?: string[];
  };
  connected_group: string[];
}

interface PluginGroupDetail {
  name: string;
  binary: string;
  parent_plugin?: string | null;
  scope: 'agent' | 'store';
  kind: string;
  source: string;
  enabled: boolean;
  pinned: boolean;
  config_disabled: boolean;
  description: string;
  requires: string[];
  emit_schemes: string[];
  on: string[];
  emits: string[];
  lifecycle_emits: string[];
  state_reads: string[];
  state_writes: string[];
  tools: string[];
  funcs: PluginFuncContract[];
  config_schema?: Record<string, unknown>;
  config?: Record<string, unknown>;
  event_schemas?: Record<string, unknown>;
  findings: PluginContractFinding[];
  disable_impact?: PluginGroupToggleImpact | null;
}

interface PluginCrossScopeRelay {
  src_scope: 'agent' | 'store';
  src_topic: string;
  dst_scope: 'agent' | 'store';
  dst_topic: string;
  via_group?: string | null;
}

interface PluginLiveWireEvent {
  seq?: number;
  kind: string;
  actor?: string;
  target?: string;
  scope?: string;
  created_at?: string | number;
  payload?: unknown;
}

interface PluginDetails {
  description: string;
  scope?: string;
  kind?: string;
  pinned?: boolean;
  cmd: string[];
  rpc_version: number;
  allowed_capabilities: string[];
  allow_in_subagent: boolean;
  emit_allow: string[];
  requires?: string[];
  emit_schemes?: string[];
  consumes: string[];
  emits: string[];
  lifecycle_emits?: string[];
  state_reads?: string[];
  state_writes?: string[];
  event_schemas?: Record<string, unknown>;
  groups?: PluginGroupDetail[];
  tools: PluginToolDetail[];
  callbacks: PluginCallbackDetail[];
  tables: PluginTableDetail[];
  widgets: PluginWidgetDetail[];
  layouts: PluginLayoutDetail[];
  skills: PluginSkillDetail[];
  models: PluginModelDetail[];
  sources: PluginSourceDetail[];
  contract_warnings: string[];
  contract_findings?: PluginContractFinding[];
}

interface PluginImpact {
  tools: string[];
  widgets: string[];
  layouts: string[];
  skills: string[];
  models: string[];
  owned_tables: string[];
  emitted_events: string[];
  downstream_plugins: string[];
  downstream_widgets: string[];
  broken_requires?: string[];
  dangling_listeners?: string[];
  orphan_emitters?: string[];
  incomplete_state_keys?: string[];
  co_toggle_group?: string[];
}

interface PluginGraphNode {
  id: string;
  kind: string;
  label: string;
  sublabel: string;
  plugin?: string | null;
  status?: string | null;
  meta: Record<string, unknown>;
}

interface PluginGraphEdge {
  id: string;
  src: string;
  dst: string;
  kind: string;
  label: string;
  meta: Record<string, unknown>;
}

interface PluginGraphStats {
  plugins: number;
  running_plugins: number;
  groups?: number;
  disabled_groups?: number;
  agent_groups?: number;
  store_groups?: number;
  funcs?: number;
  state_keys?: number;
  events: number;
  tools: number;
  tables: number;
  widgets: number;
  layouts: number;
  skills: number;
  models: number;
  edges: number;
  errors?: number;
  warnings: number;
  issues?: number;
}

interface PluginGraphPayload {
  nodes: PluginGraphNode[];
  edges: PluginGraphEdge[];
  stats: PluginGraphStats;
  groups?: PluginGroupDetail[];
  checks?: PluginContractCheckSummary[];
  report?: PluginContractReport;
  relays?: PluginCrossScopeRelay[];
}

interface PluginRecordRow {
  name: string;
  path: string;
  enabled: boolean;
  config_disabled?: boolean;
  removed?: boolean;
  source: string;
  plugin_version?: string | null;
  description?: string;
  capabilities?: string[];
  widgets_count?: number;
  layouts_count?: number;
  tools_count?: number;
  skills_count?: number;
  manifest_error?: string | null;
  version?: number;
  runtime?: PluginRuntimeStatus | null;
  details?: PluginDetails | null;
  impact?: PluginImpact | null;
}

interface SkillPathRow {
  id: string;
  path: string;
  enabled: boolean;
  removed?: boolean;
  source: string;
  skills_count?: number;
  manifest_error?: string | null;
  version?: number;
}

interface TagCatalogItem {
  name: string;
  count: number;
  node_count?: number;
  created_at?: number;
}

interface NodeTagLink {
  node_id: string;
  tag: string;
  created_at?: number;
}

interface SimilarNodeHit {
  node_id: string;
  title?: string;
  score: number;
  shared_tags: string[];
  tags?: string[];
  version?: number;
}

type ShortcutAction =
  | 'toggle_omni'
  | 'toggle_feedback'
  | 'toggle_aux'
  | 'focus_tmux_cmd'
  | 'refresh'
  | 'open_settings'
  | 'next_window'
  | 'prev_window'
  | 'dismiss';

type UiShortcutsMap = Record<ShortcutAction, string> & {
  custom?: Record<string, string>;
};

interface ImpShortcutsApi {
  get: () => UiShortcutsMap;
  set: (next: Partial<UiShortcutsMap> | null | undefined) => UiShortcutsMap;
  format: (chord: string) => string;
  isOmniOpen: () => boolean;
  openOmni: (prefill?: string) => Promise<void>;
  closeOmni: () => Promise<void>;
  toggleOmni: () => Promise<void>;
  runAction: (action: ShortcutAction) => Promise<boolean>;
}

interface StoreState {
  agents: AgentSummary[];
  nodes: StoreNode[];
  edges: StoreEdge[];
  events: StoreEventRow[];
  conversation: ConversationMessage[];
  models: Array<ModelCatalogItem | string>;
  default_model?: string | null;
  server_now_ms?: number;
  quota_buckets?: QuotaBucketItem[];
  switch_plan?: SwitchRecommendation[];
  usage_summary?: UsageSummary;
  skills: SkillDefinition[];
  role_skills: RoleSkillRule[];
  agent_skills: AgentSkillState[];
  skill_paths?: SkillPathRow[];
  plugins?: PluginRecordRow[];
  disabled_plugins?: string[];
  tags: TagCatalogItem[];
  node_tags: NodeTagLink[];
  plugin_widgets?: PluginWidgetDesc[];
  plugin_layouts?: PluginLayoutDesc[];
  plugin_objects?: PluginOmniboxObjectView[];
  plugin_statuses?: Record<string, PluginRuntimeStatus>;
  plugin_host_lock_held?: boolean;
  oop_widgets?: PluginWidgetDesc[];
  oop_layouts?: PluginLayoutDesc[];
  update_status: UpdateStatus | null;
  upgrade_enabled: boolean;
  allow_restart?: boolean;
  hot_reload?: boolean;
  construction_mode?: boolean;
  shortcuts?: Partial<UiShortcutsMap>;
  commands?: Record<string, UiCommandConfig>;
  feedback?: {
    developer_mode?: boolean;
    feedback_configured?: boolean;
    hook_configured?: boolean;
  };
  ui_version?: string;
  boot_id?: string;
  human_user?: string;
  store_path?: string;
  available_stores?: string[];
  active_store_id?: string;
  mounted_stores?: MountedStoreDesc[];
  windows?: StoreWindowDesc[];
  swarm_online?: boolean;
  live_agents?: number;
  channel_tag?: string | null;
  thread_root_id?: string | null;
  is_warm_snapshot?: boolean;
}

interface TraceSkillChip {
  name?: string;
  origin?: string;
  trigger?: string;
  matched?: string;
  via?: string;
  source?: string;
}

interface TraceRow {
  seq?: number;
  agent_id?: string;
  turn?: number | string;
  turn_id?: number | string;
  step?: number | string;
  kind?: string;
  payload?: Record<string, unknown> | null;
}

interface ApiRequestOptions {
  method?: string;
  body?: unknown;
  timeoutMs?: number;
  signal?: AbortSignal;
}

interface ApiResponse<T = Record<string, unknown>> {
  ok: boolean;
  status: number;
  data: T;
}

interface ComposerMentionCandidate {
  label: string;
  insert: string;
  handle: string;
  kind?: string;
  detail?: string;
}

interface ComposerTagCandidate {
  name: string;
  label: string;
  insert: string;
  detail?: string;
}

interface ComposerPendingAttachment {
  id: string;
  file: File;
  name: string;
  mimeType: string;
  size: number;
  isImage: boolean;
  previewUrl?: string;
}

interface SlackAttachment {
  id: string;
  url: string;
  filename: string;
  mime_type: string;
  size_bytes?: number;
  is_image?: boolean;
}

interface ComposerConfig {
  placeholder?: string;
  submitLabel?: string;
  draftKey?: string | null;
  rich?: boolean;
  toolbarOpen?: boolean;
  disableLeadingQuoteTrigger?: boolean;
  getMentions?: () => ComposerMentionCandidate[];
  getTags?: () => ComposerTagCandidate[];
  onSubmit?: (
    trimmed: string,
    raw: string,
    attachments?: ComposerPendingAttachment[],
  ) => boolean | void | Promise<boolean | void>;
}

interface BadgeOptions {
  variant?: 'pill' | 'state' | string;
  state?: string;
  title?: string;
}

type DetailKVPair = [string, unknown] | {label: string; value: unknown};

interface FabConfig {
  label?: string;
  title?: string;
  onClick?: (e: MouseEvent) => void;
}

interface BugIconOptions {
  className?: string;
  size?: number;
  strokeWidth?: number;
}

interface FeedbackFabConfig {
  title?: string;
  ariaLabel?: string;
  storageKey?: string;
  floating?: boolean;
  draggable?: boolean;
  hidden?: boolean;
  position?: {x: number; y: number};
  onClick?: (e: MouseEvent) => void;
}

interface FeedbackPaneContext {
  pane_id: string;
  widget: string;
  title?: string;
  window?: string;
  window_id?: string;
  plugin_id?: string;
}

type FeedbackStatus = 'open' | 'triaged' | 'resolved' | 'archived';
type FeedbackHookStatus = 'disabled' | 'pending' | 'sent' | 'failed';

interface FeedbackHookInfo {
  configured?: boolean;
  executed?: boolean;
  status?: FeedbackHookStatus | string;
  error?: string;
  output?: unknown;
  finished_ms?: number;
}

interface FeedbackAttachmentItem {
  blob_id: string;
  url: string;
  filename: string;
  mime_type: string;
  size_bytes: number;
}

interface FeedbackItem {
  id: string;
  store_id?: string;
  version: number;
  owner: string;
  status: FeedbackStatus;
  title: string;
  body: string;
  text: string;
  context?: Record<string, unknown>;
  attachments?: FeedbackAttachmentItem[];
  hook?: FeedbackHookInfo | null;
  triage_note?: string | null;
  created_ms: number;
  created_at?: number;
  updated_at?: number;
  triaged_at_ms?: number | null;
}

interface FeedbackCounts {
  open: number;
  triaged: number;
  resolved: number;
  archived: number;
  total: number;
}

interface FeedbackOpenOptions {
  targetEl?: HTMLElement | null;
  pane?: FeedbackPaneContext | null;
  mode?: 'compose' | 'triage';
}

interface FeedbackComposerOptions {
  onClose?: () => void;
  autoCapture?: boolean;
  isModal?: boolean;
  isActive?: () => boolean;
  targetEl?: HTMLElement | null;
  pane?: FeedbackPaneContext | null;
}

interface FeedbackComposerController {
  triggerAutoCapture: () => void;
  focusTitle: () => void;
  reset: () => void;
  prepareForOpen: (autoCapture?: boolean) => void;
  setContext: (ctx?: TmuxWidgetContext | null) => void;
  setTarget: (targetEl?: HTMLElement | null, pane?: FeedbackPaneContext | null) => void;
  destroy: () => void;
}

interface FeedbackModalConfig {
  context?: TmuxWidgetContext | null;
  autoCapture?: boolean;
  onOpenChange?: (open: boolean) => void;
  targetEl?: HTMLElement | null;
  pane?: FeedbackPaneContext | null;
  renderTriage?: (
    hostEl: HTMLElement,
    opts?: { onSwitchToCompose?: () => void },
  ) => () => void;
}

interface ImpFeedbackFabElement extends HTMLElement {
  config: FeedbackFabConfig;
  readonly button: HTMLButtonElement | null;
  setPosition: (x: number, y: number, persist?: boolean) => void;
}

interface ImpFeedbackModalElement extends HTMLElement {
  config: FeedbackModalConfig;
  isOpen: () => boolean;
  open: () => void;
  close: () => void;
  reset: () => void;
  focusTitle: () => void;
  setMode?: (mode: 'compose' | 'triage') => void;
}

interface ItemRowConfig {
  selected?: boolean;
  pressed?: boolean;
  leading?: Node;
  title?: string | number | null;
  monoTitle?: boolean;
  tags?: Array<Node | null | undefined>;
  trailing?: Node;
  subtitle?: string;
  extra?: Node;
  ariaLabel?: string;
  onClick?: (e: Event) => void;
}

type PopupVariant = 'modal' | 'danger' | 'popover' | 'drawer' | 'sheet';
type PopupSide = 'right' | 'left';
type ShellOverlayMode = 'modal' | 'drawer' | 'sheet' | 'popout';

interface ImpOverlayEntry {
  readonly id: string;
  readonly kind: string;
  readonly title: string;
  readonly mode: ShellOverlayMode;
  readonly side: PopupSide;
  readonly sourcePaneId?: string;
  readonly sourceWindowId?: string;
}

interface ImpOverlayApi {
  open: (
    spec: ShellOverlayOpenOptions & {
      kind: string;
      title?: string;
      spec?: Record<string, unknown> | null;
    },
  ) => string;
  openDrawer: (
    spec: Omit<ShellOverlayOpenOptions, 'mode'> & {
      kind: string;
      title?: string;
      spec?: Record<string, unknown> | null;
    },
  ) => string;
  openSheet: (
    spec: Omit<ShellOverlayOpenOptions, 'mode'> & {
      kind: string;
      title?: string;
      spec?: Record<string, unknown> | null;
    },
  ) => string;
  popoutPane: (
    paneId?: string | null,
    opts?: Omit<ShellOverlayOpenOptions, 'sourcePaneId'>,
  ) => string | null;
  close: (id?: string) => boolean;
  closeTop: () => boolean;
  closeAll: () => void;
  isOpen: (id?: string) => boolean;
  list: () => ImpOverlayEntry[];
  sync: () => void;
  destroy: () => void;
}

interface ShellOverlayOpenOptions {
  id?: string;
  mode?: ShellOverlayMode;
  side?: PopupSide;
  width?: string;
  height?: string;
  mobileSheet?: boolean;
  allowSplit?: boolean;
  topLayer?: boolean;
  sourcePaneId?: string;
  sourceWindowId?: string;
  focusTrigger?: HTMLElement | null;
}

interface PopupConfig {
  id?: string;
  className?: string;
  cardId?: string;
  cardClassName?: string;
  title?: string;
  ariaLabel?: string;
  width?: string;
  height?: string;
  content?: Node;
  headerActions?: HTMLElement[];
  hideHeader?: boolean;
  flushBody?: boolean;
  open?: boolean;
  closeOnBackdrop?: boolean;
  closeOnEsc?: boolean;
  trapFocus?: boolean;
  restoreFocus?: boolean;
  inertBackground?: boolean;
  topLayer?: boolean;
  mobileSheet?: boolean;
  sheetDrag?: boolean;
  side?: PopupSide;
  anchor?: HTMLElement | null;
  focusTrigger?: HTMLElement | null;
  variant?: PopupVariant;
  onBeforeEsc?: () => boolean | void;
  onClose?: () => void;
}

interface ImpPopupElement extends HTMLElement {
  config: PopupConfig;
  bodyEl: HTMLDivElement | null;
  cardEl: HTMLDivElement | null;
  isOpen: () => boolean;
  isSheetPresentation?: () => boolean;
  open: (anchor?: HTMLElement | null, focusTrigger?: HTMLElement | null) => void;
  close: () => void;
  waitForClose?: () => Promise<void>;
  focusInitial: () => void;
}

interface ToolbarOptions {
  ariaLabel?: string;
}

interface FieldOption {
  value: string;
  label: string;
  disabled?: boolean;
}

interface FieldConfig {
  id?: string;
  label: string;
  name?: string;
  type?:
    | 'text'
    | 'search'
    | 'email'
    | 'number'
    | 'password'
    | 'url'
    | 'textarea'
    | 'select'
    | 'checkbox';
  control?: HTMLElement;
  value?: string;
  checked?: boolean;
  placeholder?: string;
  hint?: string;
  error?: string;
  required?: boolean;
  disabled?: boolean;
  rows?: number;
  options?: FieldOption[];
  onInput?: (value: string, ev: Event) => void;
  onChange?: (value: string, ev: Event) => void;
}

interface ImpFieldElement extends HTMLElement {
  config: FieldConfig;
  value: string;
  checked: boolean;
  error: string;
  readonly controlEl: HTMLElement | null;
  setError: (message: string) => void;
}

interface TabItemConfig {
  id: string;
  label: string;
  badge?: string | number;
  disabled?: boolean;
  title?: string;
}

interface TabsConfig {
  items: TabItemConfig[];
  activeId?: string;
  ariaLabel?: string;
  actions?: Array<Node | null | undefined>;
  variant?: 'tabs' | 'pills';
  onSelect?: (id: string) => void;
}

interface ImpTabsElement extends HTMLElement {
  config: TabsConfig;
  setActive: (id: string) => void;
}

interface ChipConfig {
  label: string;
  pressed?: boolean;
  disabled?: boolean;
  title?: string;
  onClick?: (e: MouseEvent) => void;
}

interface SectionConfig {
  title: string;
  count?: number | string;
  badge?: Node | null;
  collapsed?: boolean;
  collapsible?: boolean;
  actions?: Array<Node | null | undefined>;
  content?: Node | null;
  onToggle?: (collapsed: boolean) => void;
}

interface ImpSectionElement extends HTMLElement {
  config: SectionConfig;
  readonly bodyEl: HTMLElement | null;
  setCollapsed: (collapsed: boolean) => void;
}

interface KpiItemConfig {
  label: string;
  value: string | number;
  delta?: string;
  tone?: 'default' | 'ok' | 'warn' | 'bad' | 'accent';
  title?: string;
  onClick?: (e: MouseEvent) => void;
}

interface KpiStripConfig {
  items: KpiItemConfig[];
}

interface StateCardConfig {
  state: 'empty' | 'error' | 'loading' | 'info';
  title: string;
  message?: string;
  actionLabel?: string;
  onAction?: (e: MouseEvent) => void;
}

interface SkeletonConfig {
  variant?: 'list' | 'kv' | 'chart';
  lines?: number;
}

interface StreamLogConfig<T = unknown> {
  mono?: boolean;
  entries?: T[];
  emptyText?: string;
  renderEntry?: (entry: T) => Node | null | undefined;
}

type IconName =
  | 'close'
  | 'chevron-down'
  | 'chevron-right'
  | 'more'
  | 'plus'
  | 'refresh'
  | 'search'
  | 'check'
  | 'warn'
  | 'info'
  | 'error'
  | 'loading'
  | 'split-h'
  | 'split-v'
  | 'zoom'
  | 'unzoom'
  | 'popout'
  | 'drawer'
  | 'settings'
  | 'back'
  | 'update'
  | 'command'
  | 'bug'
  | 'chat'
  | 'quota';

interface IconOptions {
  size?: number;
  strokeWidth?: number;
  className?: string;
}

type ButtonVariant = 'tonal' | 'filled' | 'outlined' | 'ghost' | 'danger';
type ButtonSize = 'sm' | 'md' | 'icon';

interface ButtonConfig {
  id?: string;
  label?: string;
  variant?: ButtonVariant;
  size?: ButtonSize;
  type?: 'button' | 'submit' | 'reset';
  icon?: IconName | Node | null;
  loading?: boolean;
  pressed?: boolean;
  disabled?: boolean;
  className?: string;
  ariaLabel?: string;
  title?: string;
  onClick?: (e: MouseEvent) => void;
}

interface ImpButtonElement extends HTMLElement {
  config: ButtonConfig;
  readonly buttonElement: HTMLButtonElement | null;
  setLoading: (loading: boolean) => void;
  setPressed: (pressed: boolean | undefined) => void;
}

interface CardConfig {
  elevation?: 'low' | 'base' | 'high';
  title?: string;
  subtitle?: string;
  actions?: Node | Node[] | null;
  body?: Node | Node[] | string | null;
  footer?: Node | string | null;
  interactive?: boolean;
  selected?: boolean;
  disabled?: boolean;
  className?: string;
  onClick?: (e: MouseEvent) => void;
}

interface ImpCardElement extends HTMLElement {
  config: CardConfig;
}

type BannerTone = 'info' | 'ok' | 'warn' | 'bad';

interface BannerConfig {
  tone?: BannerTone;
  title?: string;
  message: Node | string;
  actionLabel?: string;
  onAction?: () => void;
  dismissible?: boolean;
  onDismiss?: () => void;
}

interface ImpBannerElement extends HTMLElement {
  config: BannerConfig;
}

interface MenuItemConfig {
  id?: string;
  label: string;
  icon?: IconName | Node | null;
  danger?: boolean;
  disabled?: boolean;
  selected?: boolean;
  attrs?: Record<string, string>;
  onSelect?: (item: MenuItemConfig) => void;
}

interface MenuConfig {
  role?: 'menu' | 'listbox';
  ariaLabel?: string;
  anchor?: HTMLElement | null;
  positionMode?: 'absolute' | 'fixed';
  restoreFocusOnSelect?: boolean;
  className?: string;
  items: MenuItemConfig[];
  onSelect?: (item: MenuItemConfig) => void;
  onClose?: () => void;
}

interface ImpMenuElement extends HTMLElement {
  config: MenuConfig;
  isOpen: () => boolean;
  open: (anchor?: HTMLElement | null) => void;
  close: (restoreFocus?: boolean) => void;
  toggle: (anchor?: HTMLElement | null) => void;
}

interface ImpSourceLink {
  label: string;
  kind: string;
  url?: string | null;
  path?: string | null;
  detail?: string | null;
  surface?: string | null;
}

interface ImpSvgSeries {
  key: string;
  label: string;
  color: string;
  values: Array<number | null>;
  points?: Array<{ tsMs: number; value: number | null }>;
  hidden: boolean;
}

interface ImpThresholdLine {
  value: number;
  label?: string;
  color?: string;
}

interface ImpMultiSeriesOpts {
  yMode?: 'percent' | 'auto';
  yFmt?: (v: number) => string;
  yUnit?: string;
  emptyText?: string;
  fillArea?: boolean;
  integerTicks?: boolean;
  xDomain?: { minTs: number; maxTs: number };
  splitDropThreshold?: number;
  thresholdLines?: readonly ImpThresholdLine[];
}

interface ImpQuotaBucketView {
  bucketKey: string;
  bucketId: string;
  surface: string;
  displayName: string;
  noLimit: boolean;
  usedPct: number | null;
  remainingPct: number | null;
  usedUnitsEst: number | null;
  capacity: number | null;
  capacityUnit: string;
  burnPctPerHr: number | null;
  burnWindowLabel?: string;
  sharedModelCount?: number | null;
  estWeightedUnits1h?: number | null;
  estWeightedUnits24h?: number | null;
  etaExhaustMs: number | null;
  resetInMs: number | null;
  activeAgentsCount: number;
  assignedAgentsCount: number;
  history: Array<{ tsMs: number; remainingFraction: number }>;
  sourceLinks?: ImpSourceLink[];
}

interface ImpBucketAgentBinding {
  activeCount: number;
  assignedCount: number;
  activeModels: Map<string, number>;
  assignedModels: Map<string, number>;
}

interface ImpAgentBucketResolution {
  byBucket: Map<string, ImpBucketAgentBinding>;
  totalAgents: number;
  totalActiveMapped: number;
  totalAssignedMapped: number;
  useAssignedFallback: boolean;
  signature: string;
}

interface ImpQuotaUtilizationOpts {
  buckets: readonly ImpQuotaBucketView[];
  resolution: ImpAgentBucketResolution;
  scope: 'model' | 'active' | 'all';
  hiddenSeries: Set<string>;
  modelBucketKeys?: readonly string[];
  onToggleSeries?: (key: string) => void;
  onSelectModel?: (modelId: string) => void;
}

type PullToRefreshStatus = 'idle' | 'pulling' | 'ready' | 'refreshing' | 'updated' | 'error';

interface PullToRefreshLabels {
  pull?: string;
  ready?: string;
  refreshing?: string;
  idleHint?: string;
}

interface PullToRefreshOptions {
  container: HTMLElement;
  scroller: HTMLElement;
  key?: string;
  onRefresh: () => Promise<void>;
  onPullStart?: () => void;
  onWheelUp?: () => void;
  onStatusChange?: (
    status: PullToRefreshStatus,
    lastRefreshedMs: number | null,
    errorText?: string,
  ) => void;
  statusEl?: HTMLElement | null;
  disabled?: () => boolean;
  ignoreSelector?: string;
  mouseDrag?: boolean;
  pillClass?: string;
  pillDataset?: Record<string, string>;
  triggerPx?: number;
  maxPx?: number;
  wheelTriggerPx?: number;
  wheelVisibleMinPx?: number;
  wheelAtTopGraceMs?: number;
  wheelInertiaIdleMs?: number;
  cooldownMs?: number;
  minRefreshMs?: number;
  timeoutMs?: number;
  labels?: PullToRefreshLabels;
}

interface PullToRefreshHandle {
  pill: HTMLElement;
  statusEl: HTMLElement | null;
  triggerRefresh: () => Promise<void>;
  cancelPendingPull: () => void;
  isRefreshing: () => boolean;
  getLastRefreshedAt: () => number | null;
  syncStatus: () => void;
  destroy: () => void;
}

interface PullToRefreshElementConfig {
  key?: string;
  scroller?: HTMLElement;
  statusEl?: HTMLElement | null;
  showStatus?: boolean;
  mouseDrag?: boolean;
  labels?: PullToRefreshLabels;
  onPullStart?: () => void;
  onWheelUp?: () => void;
  onRefresh?: () => Promise<void>;
  onStatusChange?: (
    status: PullToRefreshStatus,
    lastRefreshedMs: number | null,
    errorText?: string,
  ) => void;
}

interface ImpPullToRefreshElement extends HTMLElement {
  config: PullToRefreshElementConfig;
  readonly scrollerEl: HTMLElement | null;
  readonly statusEl: HTMLElement | null;
  readonly handle: PullToRefreshHandle | null;
  triggerRefresh: () => Promise<void>;
}

interface MotionResult {
  finished: boolean;
  cancelled: boolean;
}

type MotionEnterPreset =
  | 'fade'
  | 'pop'
  | 'modal'
  | 'scrim'
  | 'toast'
  | 'slide-forward'
  | 'slide-back'
  | 'item';

type MotionDismissPreset =
  | 'fade'
  | 'pop'
  | 'modal'
  | 'scrim'
  | 'toast'
  | 'slide-forward'
  | 'slide-back';

interface MotionAnimateOpts {
  durationMs?: number;
  delayMs?: number;
  easing?: string;
  direction?: 'up' | 'down' | 'left' | 'right';
  distancePx?: number;
  unhide?: boolean;
  keyframes?: Keyframe[];
}

interface MotionScrollOpts {
  top?: number;
  left?: number;
  durationMs?: number;
  onCancel?: () => void;
  onFinish?: () => void;
}

interface MotionHeightOpts {
  durationMs?: number;
  easing?: string;
  hiddenClass?: string;
  onComplete?: () => void;
}

type MotionIconKind =
  | 'gear-spin'
  | 'bug-scurry'
  | 'refresh-spin'
  | 'icon-swap'
  | 'nudge';

interface MotionIconOpts {
  mode?: 'once' | 'busy';
  minDurationMs?: number;
  direction?: 'left' | 'right' | 'up' | 'down';
}

interface MotionIconHandle {
  stop: () => void;
  cancel: () => void;
  readonly active: boolean;
}

interface SlidingIndicatorOpts {
  container: HTMLElement;
  host?: HTMLElement;
  activeSelector: string;
  mode?: 'underline' | 'pill';
  indicatorClass?: string;
}

interface SlidingIndicatorHandle {
  readonly element: HTMLSpanElement;
  sync: (instant?: boolean) => void;
  scheduleSync?: (instant?: boolean) => void;
  setProgress: (
    fromEl: HTMLElement | null,
    toEl: HTMLElement | null,
    t: number,
  ) => void;
  destroy: () => void;
}

interface SwipePagerOpts {
  surface: HTMLElement;
  getTrack: () => HTMLElement | null;
  canSwipe: (dir: -1 | 1) => boolean;
  isEnabled?: () => boolean;
  onProgress?: (fraction: number, dir: -1 | 1, offsetPx: number) => void;
  onCommit: (dir: -1 | 1, remainingPx: number) => void;
  onCancel?: () => void;
  commitRatio?: number;
  minCommitPx?: number;
  velocityCommitPxPerMs?: number;
  axisSlopPx?: number;
  maxRubberBandPx?: number;
  edgeGuardPx?: number;
}

interface SwipePagerHandle {
  destroy: () => void;
  cancel: () => void;
}

interface MotionFlipOpts {
  durationMs?: number;
  easing?: string;
  scale?: boolean;
}

interface ImpMotionApi {
  readonly easing: {
    readonly springLinear: string;
    readonly springSettled: string;
    readonly easeOut: string;
    readonly easeDrawer: string;
    readonly easeIn: string;
  };
  readonly duration: {
    readonly instant: number;
    readonly fast: number;
    readonly enter: number;
    readonly exit: number;
    readonly panel: number;
    readonly toast: number;
    readonly spring: number;
  };
  prefersReducedMotion: () => boolean;
  cancelMotion: (el: HTMLElement | null | undefined) => void;
  animateEnter: (
    el: HTMLElement | null | undefined,
    preset?: MotionEnterPreset,
    opts?: MotionAnimateOpts,
  ) => Promise<MotionResult>;
  animateDismiss: (
    el: HTMLElement | null | undefined,
    preset?: MotionDismissPreset,
    onComplete?: () => void,
    opts?: MotionAnimateOpts,
  ) => Promise<MotionResult>;
  animateHeight: (
    el: HTMLElement | null | undefined,
    expand: boolean,
    opts?: MotionHeightOpts,
  ) => Promise<MotionResult>;
  animateScroll: (
    scroller: HTMLElement | null | undefined,
    opts: MotionScrollOpts,
  ) => Promise<MotionResult>;
  cancelScroll: (scroller: HTMLElement | null | undefined) => void;
  animateIconAction: (
    el: Element | null | undefined,
    kind: MotionIconKind,
    opts?: MotionIconOpts,
  ) => MotionIconHandle;
  attachSlidingIndicator: (opts: SlidingIndicatorOpts) => SlidingIndicatorHandle;
  attachSwipePager: (opts: SwipePagerOpts) => SwipePagerHandle;
  animateFlip: (
    elements: HTMLElement | readonly HTMLElement[],
    mutate: () => void,
    opts?: MotionFlipOpts,
  ) => Promise<MotionResult>;
}

type ConstructionStage = 'shell' | 'skeleton' | 'controls' | 'live';
type ConstructionDoorKind = 'two-way' | 'one-way';

interface ImpConstructionApi {
  isEnabled: () => boolean;
  setEnabled: (enabled: boolean, opts?: { persistLocal?: boolean }) => boolean;
  syncFromConfig: (enabled: unknown) => boolean;
  shouldAnimate: (target?: Element | null) => boolean;
  ensureStyles: () => void;
  reconcile: <T extends HTMLElement = HTMLElement>(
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
    opts?: {
      defaultStage?: ConstructionStage;
      staggerMs?: number;
      maxStaggerItems?: number;
      animate?: boolean;
      door?: ConstructionDoorKind;
    },
  ) => {
    elements: HTMLElement[];
    inserted: HTMLElement[];
    retained: HTMLElement[];
    removed: HTMLElement[];
  };
  animateStage: (
    el: HTMLElement | null | undefined,
    stage: ConstructionStage,
    opts?: {
      durationMs?: number;
      delayMs?: number;
      door?: ConstructionDoorKind;
      crossFade?: boolean;
    },
  ) => Promise<MotionResult>;
  animateFlip: (
    elements: HTMLElement | readonly HTMLElement[],
    mutate: () => void,
    opts?: MotionFlipOpts,
  ) => Promise<MotionResult>;
  cancel: (el: HTMLElement | null | undefined) => void;
}

type ImpFilterOp = ':' | '=' | '!=' | '=~' | '!~' | '>' | '<' | '>=' | '<=';

type ImpFilterAst =
  | { kind: 'and' | 'or'; children: ImpFilterAst[] }
  | { kind: 'not'; child: ImpFilterAst }
  | { kind: 'term'; value: string; quoted?: boolean }
  | { kind: 'facet'; key: string; op: ImpFilterOp; value: string; quoted?: boolean };

interface ImpFilterFacetDef {
  key: string;
  label?: string;
  aliases?: readonly string[];
  description?: string;
  defaultOp?: ImpFilterOp;
  values?: readonly (string | { value: string; label?: string; description?: string })[];
}

interface ImpFilterSuggestion {
  id: string;
  kind: 'facet-key' | 'facet-value' | 'operator' | 'group' | 'sort';
  insertText: string;
  label: string;
  description?: string;
  keepOpen?: boolean;
}

interface ImpFilterBarState {
  query: string;
  ast: ImpFilterAst | null;
  selectedChips: string[];
  sortId: string;
  groupId: string;
}

interface ImpFilterBarConfig {
  query?: string;
  placeholder?: string;
  chips?: readonly { id: string; label: string }[];
  selectedChips?: readonly string[];
  sortOptions?: readonly { id: string; label: string }[];
  sortId?: string;
  groupOptions?: readonly { id: string; label: string }[];
  groupId?: string;
  facets?: readonly ImpFilterFacetDef[];
  enableOperators?: boolean;
  enableAutocomplete?: boolean;
  suggestions?: (
    raw: string,
    cursor: number,
    cfg: ImpFilterBarConfig,
  ) => readonly ImpFilterSuggestion[];
  resultCount?: number;
  onChange: (state: ImpFilterBarState) => void;
  onReset?: () => void;
  className?: string;
}

type TimeseriesStrokeStyle = 'solid' | 'dotted' | 'dashed';
type TimeseriesYScale = 'linear' | 'log';
type TimeseriesYMode = 'auto' | 'percent';

interface TimeseriesPoint {
  tsMs: number;
  value: number | null;
}

interface TimeseriesSeries {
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

interface TimeseriesBand {
  key?: string;
  startTsMs: number;
  endTsMs: number;
  label?: string;
  tone?: 'bad' | 'warn' | 'accent' | 'ok';
  color?: string;
  capColor?: string;
  minWidthPx?: number;
}

interface TimeseriesThreshold {
  key?: string;
  value: number;
  label?: string;
  color?: string;
  strokeStyle?: TimeseriesStrokeStyle;
  strokeWidth?: number;
}

interface TimeseriesMarker {
  key?: string;
  tsMs: number;
  label?: string;
  color?: string;
  strokeStyle?: TimeseriesStrokeStyle;
}

interface TimeseriesBreachContext {
  tsMs: number;
  value: number;
  ceiling: number;
  index: number;
}

interface TimeseriesBreachFill {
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

interface TimeseriesFocusEntry {
  key: string;
  label: string;
  color: string;
  value: number | null;
  formatted: string;
}

interface TimeseriesFocusContext {
  index: number;
  tsMs: number | null;
  timeLabel: string;
  entries: readonly TimeseriesFocusEntry[];
}

interface TimeseriesTooltipData {
  title?: string;
  lines?: readonly string[];
}

interface TimeseriesChartConfig {
  series: readonly TimeseriesSeries[];
  xLabels?: readonly string[];
  xDomain?: { minTs: number; maxTs: number };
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

interface FeedChip {
  label: string;
  title?: string;
  ariaLabel?: string;
  tone?: 'neutral' | 'accent' | 'ok' | 'warn' | 'bad';
  className?: string;
  onClick?: (ev: MouseEvent) => void;
}

interface FeedAction {
  id?: string;
  label: string;
  icon?: IconName;
  title?: string;
  ariaLabel?: string;
  tone?: 'neutral' | 'accent' | 'danger';
  className?: string;
  onClick: (ev: MouseEvent) => void;
}

interface FeedItemConfig {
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

interface FeedConfig {
  items: readonly FeedItemConfig[];
  empty?: StateCardConfig | string | null;
  loading?: boolean;
  loadingText?: string;
  className?: string;
  ariaLabel?: string;
  stickToBottom?: boolean;
  externalScroller?: boolean;
  unreadDividerBeforeKey?: string | null;
  unreadDividerLabel?: string;
  door?: ConstructionDoorKind;
  animateNew?: boolean;
}

interface FeedComposerConfig {
  header?: Node | null;
  banner?: Node | null;
  feed?: FeedConfig | HTMLElement | null;
  feedClass?: string;
  bodyClass?: string;
  composer?: ComposerConfig | HTMLElement | null;
  composerPlacement?: 'bottom' | 'top';
  dockClass?: string;
  dockAttrs?: Record<string, string>;
}

interface MessageFeedHistoryLabels {
  loading?: string;
  loadMore?: string;
  beginning?: string;
}

interface MessageFeedConfig {
  items: readonly FeedItemConfig[];
  header?: Node | null;
  leading?: Node | null;
  trailing?: Node | null;
  banner?: Node | null;
  empty?: StateCardConfig | string | null;
  loading?: boolean;
  loadingText?: string;
  unreadDividerBeforeKey?: string | null;
  unreadDividerLabel?: string;
  hasMore?: boolean;
  loadingOlder?: boolean;
  onLoadOlder?: () => boolean | void | Promise<boolean | void>;
  autoFill?: boolean;
  eagerLoadThresholdPx?: number;
  historyLabels?: MessageFeedHistoryLabels;
  showBeginningLabel?: boolean;
  pullToRefresh?: boolean | Omit<PullToRefreshElementConfig, 'scroller' | 'onRefresh'>;
  refreshKey?: string;
  onRefresh?: () => void | Promise<void>;
  stickToBottom?: boolean;
  jumpThresholdPx?: number;
  jumpToLatestLabel?: string;
  composer?: ComposerConfig | HTMLElement | null;
  composerPlacement?: 'bottom' | 'top';
  className?: string;
  feedClass?: string;
  dockClass?: string;
  dockAttrs?: Record<string, string>;
  ariaLabel?: string;
  door?: ConstructionDoorKind;
  animateNew?: boolean;
}

interface PostAttachment {
  id: string;
  filename: string;
  url: string;
  mimeType?: string;
  isImage?: boolean;
}

interface PostAttachmentsOptions {
  onOpenImage?: (att: PostAttachment, anchor: HTMLElement) => void;
  className?: string;
}

interface PostMarkdownHandlers {
  onChannelClick?: (channel: string, ev: MouseEvent) => void;
  onMentionClick?: (mention: string, ev: MouseEvent) => void;
  onAuxClick?: (artifactId: string, ev: MouseEvent) => void;
  onBlobClick?: (blobSha: string, ev: MouseEvent) => void;
  onCopyCode?: (code: string, language: string) => void;
}

interface PostMarkdownOptions extends PostMarkdownHandlers {
  normalizeChannel?: (raw: string) => string;
  isSafeHref?: (raw: string) => boolean;
  collapsibleWatermark?: boolean;
  codeCopyButton?: boolean;
  collapseAfterLines?: number;
  collapseAfterChars?: number;
  className?: string;
}

interface ImpComponentApi {
  motion?: ImpMotionApi;
  construction?: ImpConstructionApi;
  ImpIcon: typeof HTMLElement;
  createIcon: (name: IconName, size?: number, cls?: string) => SVGSVGElement;
  createIconSvg: (paths: readonly string[], opts?: IconOptions | string) => SVGSVGElement;
  ImpButton: typeof HTMLElement;
  createButton: (cfg: ButtonConfig) => ImpButtonElement;
  ImpCard: typeof HTMLElement;
  createCard: (cfg: CardConfig) => ImpCardElement;
  ImpBanner: typeof HTMLElement;
  createBanner: (cfg: BannerConfig) => ImpBannerElement;
  ImpMenu: typeof HTMLElement;
  createMenu: (cfg: MenuConfig) => ImpMenuElement;
  ImpComposer: typeof HTMLElement;
  createComposer: (cfg: ComposerConfig) => HTMLElement;
  ImpBadge: typeof HTMLElement;
  ImpStatusDot: typeof HTMLElement;
  createBadge: (text: unknown, opts?: BadgeOptions) => HTMLElement;
  createStatusDot: (state: string) => HTMLElement;
  ImpRow: typeof HTMLElement;
  createItemRow: (cfg: ItemRowConfig) => HTMLElement;
  ImpToolbar: typeof HTMLElement;
  createToolbar: (
    leftItems?: Array<Node | string | null | undefined>,
    rightItems?: Array<Node | string | null | undefined>,
    opts?: ToolbarOptions,
  ) => HTMLElement;
  ImpFilterBar?: typeof HTMLElement;
  createFilterBar?: (cfg: ImpFilterBarConfig) => HTMLElement & { config: ImpFilterBarConfig; readonly state: ImpFilterBarState };
  parseFilterQuery?: (
    raw: string,
    facets?: readonly ImpFilterFacetDef[],
  ) => {
    ast: ImpFilterAst | null;
    directiveGroup?: string;
    directiveSort?: string;
    errors: string[];
  };
  evaluateFilterAst?: <T>(
    ast: ImpFilterAst | null,
    item: T,
    adapter: {
      text: (item: T) => string;
      facet?: (item: T, key: string, op: ImpFilterOp, value: string) => boolean;
      facets?: (
        item: T,
      ) => Record<
        string,
        string | number | boolean | readonly (string | number)[] | null | undefined
      >;
    },
  ) => boolean;
  evaluateFilterQuery?: <T>(
    raw: string,
    item: T,
    adapter: {
      text: (item: T) => string;
      facet?: (item: T, key: string, op: ImpFilterOp, value: string) => boolean;
      facets?: (
        item: T,
      ) => Record<
        string,
        string | number | boolean | readonly (string | number)[] | null | undefined
      >;
    },
    facets?: readonly ImpFilterFacetDef[],
  ) => boolean;
  matchFilterValue?: (candidate: unknown, op: ImpFilterOp, target: string) => boolean;
  getFilterAutocomplete?: (
    raw: string,
    cursor: number,
    cfg: ImpFilterBarConfig,
  ) => ImpFilterSuggestion[];
  applyFilterCompletion?: (
    raw: string,
    cursor: number,
    suggestion: ImpFilterSuggestion,
  ) => { value: string; cursor: number };
  ImpField: typeof HTMLElement;
  createField: (cfg: FieldConfig) => ImpFieldElement;
  ImpTabs: typeof HTMLElement;
  createTabs: (cfg: TabsConfig) => ImpTabsElement;
  createChip: (cfg: ChipConfig) => HTMLButtonElement;
  ImpTimeseriesChart?: typeof HTMLElement;
  createTimeseriesChart?: (cfg: TimeseriesChartConfig) => HTMLElement & { config: TimeseriesChartConfig };
  ensureTimeseriesChartStyles?: () => void;
  formatPtTime?: (tsMs: number) => string;
  niceAxisMax?: (rawMax: number) => number;
  ImpSection: typeof HTMLElement;
  createSection: (cfg: SectionConfig) => ImpSectionElement;
  ImpKpiStrip: typeof HTMLElement;
  createKpiStrip: (cfg: KpiStripConfig) => HTMLElement;
  ImpStateCard: typeof HTMLElement;
  createStateCard: (cfg: StateCardConfig) => HTMLElement;
  ImpSkeleton: typeof HTMLElement;
  createSkeleton: (cfg?: SkeletonConfig) => HTMLElement;
  ImpStreamLog: typeof HTMLElement;
  createStreamLog: <T = unknown>(cfg: StreamLogConfig<T>) => HTMLElement;
  ImpDetailKV: typeof HTMLElement;
  createDetailKV: (pairs: DetailKVPair[]) => HTMLElement;
  ImpPopup: typeof HTMLElement;
  createPopup: (cfg: PopupConfig) => ImpPopupElement;
  getOpenPopupStack?: () => readonly ImpPopupElement[];
  getTopOpenPopup?: () => ImpPopupElement | null;
  dismissTopPopup?: () => boolean;
  setPopoverOrigin: (popover: HTMLElement | null | undefined, anchor?: HTMLElement | null) => void;
  syncTopLayerToasts?: () => void;
  getPopupFocusables?: (root: HTMLElement) => HTMLElement[];
  isFeedbackInteractionTarget?: (target: EventTarget | null) => boolean;
  isFeedbackOverlayActive?: () => boolean;
  findFeedbackTriggerAtPoint?: (clientX: number, clientY: number, detail?: number) => HTMLElement | null;
  triggerFeedbackFromBackdropEvent?: (ev: MouseEvent | PointerEvent) => boolean;
  ImpPullToRefresh: typeof HTMLElement;
  createPullToRefresh: (cfg?: PullToRefreshElementConfig) => ImpPullToRefreshElement;
  createPullToRefreshStatus: (initialText?: string) => HTMLElement;
  attachPullToRefresh: (opts: PullToRefreshOptions) => PullToRefreshHandle;
  ensurePullToRefreshStyles?: () => void;
  ImpToast: typeof HTMLElement;
  showToast: (
    text: string,
    level?: ToastLevel,
    durationMs?: number,
  ) => HTMLElement | null;
  ImpFab: typeof HTMLElement;
  createFab: (cfg: FabConfig) => HTMLElement;
  ImpFeed?: typeof HTMLElement;
  createFeed?: (cfg: FeedConfig) => HTMLElement & { config: FeedConfig; items: readonly FeedItemConfig[] };
  feedAuthorInitials?: (name: string) => string;
  ImpFeedComposer?: typeof HTMLElement;
  createFeedComposer?: (cfg?: FeedComposerConfig) => HTMLElement & {
    config: FeedComposerConfig;
    headerSlot: HTMLDivElement;
    bodyEl: HTMLDivElement;
    bannerSlot: HTMLDivElement;
    dockEl: HTMLDivElement;
    feed: (HTMLElement & { config: FeedConfig; items: readonly FeedItemConfig[] }) | null;
    composer: (HTMLElement & { config: ComposerConfig }) | null;
    setComposerConfig: (cfg: ComposerConfig) => void;
    isNearBottom: (slopPx?: number) => boolean;
    scrollToBottom: () => void;
    scrollToBottomIfSticky: (slopPx?: number) => boolean;
  };
  ImpMessageFeed?: typeof HTMLElement;
  createMessageFeed?: (cfg?: MessageFeedConfig) => HTMLElement & {
    config: MessageFeedConfig;
    readonly feed: HTMLElement & { config: FeedConfig; items: readonly FeedItemConfig[] };
    readonly composer: (HTMLElement & { config: ComposerConfig }) | null;
    readonly pullToRefresh: ImpPullToRefreshElement;
    readonly scroller: HTMLElement;
    readonly jumpButton: HTMLButtonElement;
    readonly unseenCount: number;
    readonly stuckToBottom: boolean;
    setItems: (
      items: readonly FeedItemConfig[],
      opts?: {
        hasMore?: boolean;
        loadingOlder?: boolean;
        unreadDividerBeforeKey?: string | null;
        unreadDividerLabel?: string;
      },
    ) => void;
    setComposerConfig: (cfg: ComposerConfig) => void;
    isNearBottom: (slopPx?: number) => boolean;
    pinToBottom: () => void;
    scrollToBottom: (smooth?: boolean) => void;
    triggerRefresh: () => Promise<void>;
    loadOlder: () => Promise<boolean>;
  };
  renderPostMarkdown?: (text: string, opts?: PostMarkdownOptions) => HTMLElement;
  bindPostMarkdownInteractions?: (bodyEl: HTMLElement, handlers?: PostMarkdownHandlers) => void;
  renderPostAttachments?: (
    attachments: readonly PostAttachment[],
    opts?: PostAttachmentsOptions,
  ) => HTMLElement | null;
  extractPostWatermark?: (text: string) => { watermark: string | null; rest: string };
  isSafePostHref?: (raw: string) => boolean;
  ImpFeedbackFab: typeof HTMLElement;
  createFeedbackFab: (cfg?: FeedbackFabConfig) => ImpFeedbackFabElement;
  createBugIconSvg: (opts?: BugIconOptions) => SVGSVGElement;
  ensureFeedbackFabStyles?: () => void;
  ImpFeedbackModal: typeof HTMLElement;
  createFeedbackModal: (cfg?: FeedbackModalConfig) => ImpFeedbackModalElement;
  mountFeedbackComposer: (
    hostEl: HTMLElement,
    ctx?: TmuxWidgetContext | null,
    opts?: FeedbackComposerOptions,
  ) => FeedbackComposerController;
  ensureFeedbackModalStyles?: () => void;
  registerFeedbackModalWidget?: () => void;
  installFeedbackDiagnostics?: () => void;
  ensureComponentStyles?: () => void;
  registerComponents?: () => void;
  createDrawerHost?: (opts: {
    ariaLabel: string;
    width: string;
    className: string;
    cardClassName: string;
    dataAttr: string;
    mountInto: (container: HTMLElement, mode: 'drawer' | 'inline') => () => void;
    onClose: () => void;
  }) => {
    ensure(): ImpPopupElement;
    open(): void;
    close(): void;
    getPopup(): ImpPopupElement | null;
  };
  fmtNumber?: (value: unknown, opts?: Intl.NumberFormatOptions) => string;
  fmtCompact?: (value: unknown) => string;
  fmtPct?: (value: unknown, digits?: number) => string;
  fmtDateTime?: (
    value: number | string | Date | null | undefined,
    opts?: Intl.DateTimeFormatOptions,
  ) => string;
  fmtRelTime?: (ms: number | null | undefined, nowMs?: number) => string;
  formatPtDateTime?: (tsMs: number) => string;
  formatFreshnessAge?: (ageMs: number) => string;
  fmtRate?: (v: number, unit: string) => string;
  fmtProx?: (p: number) => string;
  fmtDurationMs?: (ms: number) => string;
  fmtDurationCompact?: (ms: number | null) => string;
  fmtElapsedMs?: (ms: number) => string;
  isSafeHttpUrl?: (raw: unknown) => boolean;
  kindBadgeLabel?: (kind: string, domain?: 'source' | 'inbox') => string;
  patchText?: (el: Element | null, next: string) => void;
  setAttrIfChanged?: (el: Element, name: string, value: string) => void;
  setDatasetIfChanged?: (el: HTMLElement, key: string, value: string) => void;
  isPaneBodyVisible?: (body: HTMLElement) => boolean;
  deferHiddenPaneRender?: (body: HTMLElement, onShow?: () => void) => boolean;
  buildStoreQuery?: (
    storeId: string | null | undefined,
    extra?: Record<string, string | undefined>,
  ) => string;
  shortNodeRef?: (id: string) => string;
  humanizeNodeStatus?: (raw: string) => string;
  stripInlineMarkdown?: (raw: string) => string;
  stripRawNodeId?: (raw: string) => string;
  appendInlineMarkdown?: (parent: HTMLElement, text: string) => void;
  deriveNodeHeadline?: (
    n: { id: string; title?: string; owner?: string; tags?: readonly string[]; body?: Record<string, unknown> | null },
    opts?: { defaultKind?: string },
  ) => string;
  deriveNodeSubtitle?: (
    n: { id: string; title?: string; owner?: string; tags?: readonly string[]; body?: Record<string, unknown> | null },
    headline: string,
  ) => string;
  renderSourceLinks?: (
    links: readonly ImpSourceLink[] | null | undefined,
    opts?: { compact?: boolean; limit?: number; emptyText?: string },
  ) => HTMLElement;
  buildQuotaBucketViews?: (
    snapBuckets: ReadonlyArray<Record<string, unknown>>,
    histBuckets: ReadonlyArray<Record<string, unknown>>,
    samples: ReadonlyArray<Record<string, unknown>>,
  ) => ImpQuotaBucketView[];
  renderMultiSeriesSvg?: (
    container: HTMLElement | null,
    seriesList: readonly ImpSvgSeries[],
    xLabels: readonly string[],
    opts?: ImpMultiSeriesOpts,
  ) => void;
  resolveAgentBuckets?: (
    buckets: readonly ImpQuotaBucketView[],
    agents: ReadonlyArray<Record<string, unknown>>,
    catalogModels?: ReadonlyArray<{
      id: string;
      aliases?: readonly string[];
      primaryBucketKey?: string;
      buckets?: readonly string[];
      bucket?: string;
    }>,
    defaultModel?: string,
  ) => ImpAgentBucketResolution;
  renderQuotaUtilizationPanel?: (
    targets: {
      subEl: HTMLElement | null;
      mapEl: HTMLElement | null;
      plotEl: HTMLElement | null;
      barsEl: HTMLElement | null;
      modelBtn?: HTMLButtonElement | null;
      activeBtn?: HTMLButtonElement | null;
      allBtn?: HTMLButtonElement | null;
    },
    opts: ImpQuotaUtilizationOpts,
  ) => void;
}

interface ImpApi {
  state: () => StoreState;
  refresh: () => Promise<void>;
  api: <T = Record<string, unknown>>(
    path: string,
    opts?: ApiRequestOptions,
  ) => Promise<ApiResponse<T>>;
  el: <K extends keyof HTMLElementTagNameMap>(
    tag: K,
    attrs?: Record<string, string>,
    ...children: Array<Node | string | null | undefined>
  ) => HTMLElementTagNameMap[K];
  agentRole: (
    a: AgentSummary | Record<string, unknown> | null | undefined,
  ) => string;
  relTime: (ms: number | null | undefined) => string;
  toast: (text: string, level?: ToastLevel, durationMs?: number) => void;
  popup: (
    kind: string,
    title: string,
    spec?: Record<string, unknown> | null,
    opts?: ShellOverlayOpenOptions,
  ) => Promise<void | Response>;
  drawer?: (
    kind: string,
    title: string,
    spec?: Record<string, unknown> | null,
    opts?: Omit<ShellOverlayOpenOptions, 'mode'>,
  ) => string;
  sheet?: (
    kind: string,
    title: string,
    spec?: Record<string, unknown> | null,
    opts?: Omit<ShellOverlayOpenOptions, 'mode'>,
  ) => string;
  popoutPane?: (
    paneId?: string | null,
    opts?: Omit<ShellOverlayOpenOptions, 'sourcePaneId'>,
  ) => string | null;
  closeOverlay?: (id?: string) => boolean;
  closePopup: () => Promise<void | Response>;
  storesFilter: () => string;
  setStoresFilter: (filter: string) => Promise<void>;
  runCmd: (payload: TmuxCmdPayload | string) => Promise<void | Response>;
  emit: (
    kind: string,
    payload?: Record<string, unknown>,
    priority?: number,
  ) => Promise<void>;
  extractPanes: (node: Record<string, unknown> | undefined) => TmuxPane[];
  ui: () => Partial<ImpComponentApi>;
  uploadBlob?: (
    att: ComposerPendingAttachment,
  ) => Promise<{ ok: true; item: SlackAttachment } | { ok: false; error: string }>;
  commands?: CommandPaletteApi;
  select?: (
    kindOrSel: { kind: string; id: string; label?: string; surfaceId?: string; data?: unknown; ts?: number } | string,
    id?: string,
    extra?: { label?: string; surfaceId?: string; data?: unknown; ts?: number },
  ) => void;
  getSelection?: (kind?: string) => { kind: string; id: string; label?: string; surfaceId?: string; data?: unknown; ts?: number } | null;
  onSelect?: (
    cb: (sel: { kind: string; id: string; label?: string; surfaceId?: string; data?: unknown; ts?: number }) => void,
    filter?: { kind?: string; replayLatest?: boolean } | string,
  ) => () => void;
  callTool?: <T = unknown>(
    tool: string,
    args?: unknown,
    opts?: { target?: { plugin: string; kind: string }; door?: 'one-way' | 'two-way'; storeId?: string },
  ) => Promise<{ ok: boolean; tool: string; data?: T; error?: string; cancelled?: boolean; door: 'one-way' | 'two-way'; raw?: unknown }>;
  theme?: {
    get: () => 'system' | 'light' | 'dark';
    set: (mode: 'system' | 'light' | 'dark') => 'light' | 'dark';
    resolved: () => 'light' | 'dark';
    cycle: () => 'system' | 'light' | 'dark';
    getDensity: () => 'compact' | 'default' | 'comfortable';
    setDensity: (density: 'compact' | 'default' | 'comfortable') => 'compact' | 'default' | 'comfortable';
    getPlugin: () => string;
    setPlugin: (id: string | null, href?: string | null) => string;
    subscribe: (cb: (info: { theme: 'system' | 'light' | 'dark'; resolvedTheme: 'light' | 'dark'; density: 'compact' | 'default' | 'comfortable' }) => void) => () => void;
  };
}

interface Window {
  TMUX_BASE?: string;
  TMUX_FLOATING?: Array<
    ((layer: HTMLElement, ctx: TmuxWidgetContext) => void) | TmuxFloatingDesc
  >;
  TMUX_SPLIT_KINDS?: SplitKindOption[];
  TMUX_WIDGETS?: Record<string, TmuxWidgetFn>;
  TMUX_MOUNT_WIDGET?: (
    body: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
    fb?: unknown,
  ) => boolean;
  TMUX_ON_NAV?: (
    eventKind: string,
    payload: Record<string, unknown>,
    ctx?: Partial<TmuxWidgetContext>,
  ) => void;
  TMUX_RERENDER?: () => void;
  TMUX_RENDER_STAGE?: (
    stage: HTMLElement,
    win: TmuxWindowRef,
    helpers: TmuxStageHelpers,
  ) => void;
  TMUX_TOAST?: (text: string, level?: ToastLevel, durationMs?: number) => void;
  TMUX_APPLY_SNAPSHOT?: (snapshot: unknown, replace?: boolean) => void;
  TMUX_RUN_CMD?: (payload: TmuxCmdPayload | string) => Promise<void> | void;
  TMUX_HARD_REFRESH?: () => Promise<void>;
  TMUX_TRACE_DELTA?: (row: TraceRow) => void;
  TMUX_TRACE_RESET?: () => void;
  IMP_MOUNT_TRAJECTORY_FEED?: (opts: {
    host: HTMLElement;
    feedEl: HTMLElement;
    toolbarHost?: HTMLElement | null;
    agentId: string;
    compact?: boolean;
  }) => { setAgent: (aid: string) => void; destroy: () => void };
  IMP?: ImpApi;
  IMP_NAV?: {
    trail: () => NavTrailEntry[];
    push: (entry: NavTrailEntry) => void;
    back: () => Promise<void>;
    jump: (index: number) => Promise<void>;
  };
  IMP_WINDOWS_CACHE?: StoreWindowDesc[];
  IMP_REFRESH_WINDOWS?: () => Promise<StoreWindowDesc[]>;
  IMP_COMPONENTS?: Partial<ImpComponentApi>;
  IMP_PENDING_WIN_SLIDE?: {
    targetWinId: string;
    dir: -1 | 1;
    distancePx?: number;
    until: number;
  } | null;
  IMP_RENDER_SANDBOXED_WIDGET?: TmuxWidgetFn;
  IMP_PANE_DRAG?: ImpPaneDragApi;
  IMP_BAR?: ImpBarApi;
  IMP_OPEN_SETTINGS?: () => Promise<boolean>;
  IMP_OPEN_SETTINGS_SECTION?: (section: string) => Promise<boolean>;
  IMP_OPEN_UPDATE_DIALOG?: (opts?: { mode?: 'inspect' | 'upgrade' | 'restart'; view?: 'info' | 'update'; anchor?: HTMLElement | null }) => void;
  IMP_PLUGIN_GRAPH?: {
    render: (
      host: HTMLElement,
      opts: {
        plugins: PluginRecordRow[];
        graph: PluginGraphPayload | null;
        recentEvents?: PluginLiveWireEvent[];
        selectedNodeId: string | null;
        filterKind: string;
        scopeFilter?: string;
        groupKindFilter?: string;
        onlyIssues?: boolean;
        searchQuery: string;
        pendingPlugins: Set<string>;
        onSelectNode: (nodeId: string | null) => void;
        onFilterKind: (kind: string) => void;
        onScopeFilter?: (scope: string) => void;
        onGroupKindFilter?: (groupKind: string) => void;
        onOnlyIssues?: (only: boolean) => void;
        onSearchQuery: (query: string) => void;
        onTogglePlugin: (name: string, enabled: boolean) => void;
        onSaveGroupConfig?: (group: string, scope: string, patch: Record<string, unknown>) => void;
        onToggleGroup?: (
          group: string,
          enabled: boolean,
          opts?: { scope?: string; force?: boolean; coToggle?: boolean },
        ) => void;
        onRunCheck?: () => void;
        onRestartPlugin: (name: string) => void;
        onRemovePlugin: (name: string) => void;
      },
    ) => void;
  };
  IMP_SKILLS_PATHS?: {
    mount: (opts?: {
      onBanner?: (banner: { kind: 'ok' | 'err' | 'info'; text: string }) => void;
      onMutated?: () => Promise<void> | void;
      shortenPath?: (path: string) => string;
      formatError?: (status: number, serverErr: string | undefined, action: string) => string;
    }) => {
      card: HTMLElement;
      update: (paths: SkillPathRow[]) => void;
      focusInput: () => void;
    };
  };
  IMP_SHORTCUTS?: ImpShortcutsApi;
  IMP_OVERLAY?: ImpOverlayApi;
  IMP_OMNI_PREFILL?: string;
  IMP_AUX?: {
    open: (artifactId?: string, version?: number) => Promise<void>;
    close: () => void;
    toggle: () => void;
    isOpen: () => boolean;
    openArtifact: (artifactId: string, version?: number) => Promise<void>;
    openBlob: (blobSha256: string, label?: string) => Promise<void>;
    refresh: () => Promise<void>;
  };
  IMP_INBOX?: {
    open: (itemId?: string) => Promise<void>;
    close: () => void;
    toggle: () => void;
    isOpen: () => boolean;
    refresh: () => Promise<void>;
    pendingCount: () => number;
  };
  IMP_BRANCHES?: {
    open: (opts?: { threadId?: string; anchorId?: string; mode?: 'lineage' | 'fork' }) => Promise<void>;
    close: () => void;
    toggle: () => void;
    isOpen: () => boolean;
    refresh: () => Promise<void>;
    activeId: () => string | null;
  };
  IMP_SSE_MUX?: {
    mode: 'shared-worker' | 'direct';
    clientId: string;
    portCount: number;
    resyncCount: number;
    lastEventId: string;
    connected: boolean;
  };
  IMP_DISABLE_SHARED_WORKER?: boolean;
  IMP_FEEDBACK?: {
    isDevMode: () => boolean;
    setDevMode: (enabled: boolean) => void;
    open: (opts?: FeedbackOpenOptions) => void;
    openTriage?: () => void;
    close: () => void;
    isOpen: () => boolean;
    decoratePanes?: (stage: HTMLElement, win?: TmuxWindowRef | null) => void;
  };
  IMP_MODEL_PICKER?: ImpModelPickerApi;
  IMP_NODE_FMT?: {
    shortNodeRef: (id: string) => string;
    humanizeNodeStatus: (raw: string) => string;
    deriveNodeHeadline: (n: StoreNode, opts?: { defaultKind?: string }) => string;
    deriveNodeSubtitle: (n: StoreNode, headline: string) => string;
  };
  IMP_AGENT_FMT?: {
    lastSeenMs: (a: AgentSummary) => number;
  };
  IMP_JUMP_TO_NODE?: (ctx: TmuxWidgetContext, nodeId: string) => Promise<void>;
  IMP_SLACK_MD?: {
    parseMentionsAndTags: (
      text: string,
      activeChannel: string,
      st: StoreState,
      normalizeChannelName: (raw: string) => string,
      isValidChannelName: (name: string) => boolean,
      structuralTags: Set<string>,
    ) => { mentions: string[]; tags: string[] };
    renderRichPostBody: (
      text: string,
      normalizeChannelName: (raw: string) => string,
      onSelectChannel: (ch: string) => void,
    ) => HTMLElement;
    renderPostAttachments: (attachments: readonly SlackAttachment[]) => HTMLElement | null;
  };
  IMP_SLACK_LIVE?: {
    renderPostLive: (
      card: HTMLElement,
      rootId: string,
      st: StoreState,
      idx: { nodesById: Map<string, StoreNode>; replyParentByNode: Map<string, string> },
      ctx: {
        normalizeChannelName: (raw: string) => string;
        onSelectChannel: (ch: string) => void;
        onSelectThread: (rootId: string) => void;
      },
    ) => void;
    renderFeedBanner: (
      bannerEl: HTMLElement,
      ch: string,
      st: StoreState,
      idx: { nodesById: Map<string, StoreNode>; replyParentByNode: Map<string, string> },
      ctx: {
        normalizeChannelName: (raw: string) => string;
        onSelectChannel: (ch: string) => void;
        onSelectThread: (rootId: string) => void;
      },
    ) => void;
    renderThreadLive: (
      slot: HTMLElement,
      ch: string,
      rootId: string,
      st: StoreState,
      idx: { nodesById: Map<string, StoreNode>; replyParentByNode: Map<string, string> },
      ctx: {
        normalizeChannelName: (raw: string) => string;
        onSelectChannel: (ch: string) => void;
        onSelectThread: (rootId: string) => void;
      },
    ) => void;
  };
  IMP_TAGS?: {
    applyNodeRowTags: (
      row: HTMLElement,
      pane: TmuxPane,
      nodeId: string,
      st: StoreState,
    ) => boolean;
  };
  IMP_SLACK_INDEX?: ImpSlackIndexApi;
  IMP_COMMANDS?: CommandPaletteApi;
  IMP_COMMAND_PALETTE_CORE?: ImpCommandPaletteCore;
  IMP_INIT_UPDATES?: (ctx: RuntimeUpdatesCtx) => RuntimeUpdatesHandle;
  IMP_INIT_SANDBOX?: (ctx: RuntimeSandboxCtx) => RuntimeSandboxHandle;
}

interface RuntimeUpdatesCtx {
  getStoreState: () => StoreState;
  getInitialUiVersion: () => string | null;
  refreshStoreState: () => Promise<void>;
  closeStoreEvents: () => void;
  clearWarmStateCache: () => void;
  connectStoreEvents: () => void;
  api: ImpApi['api'];
  toast: ImpApi['toast'];
}

interface RuntimeUpdatesHandle {
  pushUpgradeLog: (line: string) => void;
  hardRefreshApp: () => Promise<void>;
  checkForUpdates: () => Promise<UpdateStatus | null>;
  applyUpgrade: () => Promise<{ ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
  restartServer: () => Promise<{ ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
  hotReloadFrontend: () => Promise<void>;
  clickUpdatePill: () => Promise<void>;
  renderUpdatePill: () => void;
  readMetaUiVersion: () => string;
  formatReloadKey: (uiVer?: string | null, bootId?: string | null) => string | undefined;
  triggerHotReload: (msg: string, reloadKey?: string) => void;
  isReloadBusy: () => boolean;
  getUpgradeBusy: () => boolean;
  setUpgradeBusy: (v: boolean) => void;
  getUpgradeLogs: () => string[];
  syncFromServerStatus: (st?: UpdateStatus | null) => void;
  getPendingUpgradeReload: () => boolean;
  setPendingUpgradeReload: (v: boolean) => void;
  getPendingFrontendReload: () => { reason: string; key: string } | null;
  getNotifiedUpdateKey: () => string | null;
  setNotifiedUpdateKey: (v: string | null) => void;
}

interface PluginFrameEntry {
  frame: HTMLIFrameElement;
  container: HTMLElement;
  plugin: string;
  kind: string;
  tables: string[];
  subscribes: string[];
}

interface RuntimeSandboxCtx {
  getStoreState: () => StoreState;
  getHotReload: () => boolean;
  api: ImpApi['api'];
  widgetDescriptors: Map<string, WidgetDescriptor>;
  ensureSplitKind: (kind: string, title?: string) => void;
  removeSplitKind: (kind: string) => void;
  triggerHotReload: (msg: string, reloadKey?: string) => void;
  sseRefreshDebounceMs: number;
}

interface RuntimeSandboxHandle {
  syncPluginWidgetsAndLayouts: () => void;
  scheduleBroadcastPluginWidgetUpdates: (evData: Record<string, unknown> | null) => void;
  renderViewSpecWidget: (container: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
  renderSandboxedWidget: (container: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
}

interface SlackIndexData {
  channels: Array<{ name: string; rootCount: number }>;
  nodesById: Map<string, StoreNode>;
  tagsByNode: Map<string, string[]>;
  readersByNode: Map<string, string[]>;
  mentionsByNode: Map<string, string[]>;
  rootsByChannel: Map<string, StoreNode[]>;
  repliesByRoot: Map<string, StoreNode[]>;
  replyParentByNode: Map<string, string>;
}

interface ImpSlackIndexApi {
  normalizeChannelName: (raw: string) => string;
  isValidChannelName: (name: string) => boolean;
  isReadMarkerTag: (raw: string) => boolean;
  extractReadActor: (raw: string) => string;
  displayChannel: (name: string) => string;
  buildSlackIndex: (st: StoreState, activeChannelTag: string) => SlackIndexData;
  extractPostDisplay: (n: StoreNode) => {
    author: string;
    title: string;
    text: string;
    ts: number;
    attachments: SlackAttachment[];
  };
  buildMentionCandidates: (st: StoreState) => ComposerMentionCandidate[];
  buildTagCandidates: (idx: SlackIndexData, st: StoreState) => ComposerTagCandidate[];
  uploadPendingAttachments: (
    pending: ComposerPendingAttachment[],
  ) => Promise<{ ok: true; items: SlackAttachment[] } | { ok: false; error: string }>;
}

interface FeedCursor {
  before_ts: number;
  before_id: string;
}

interface FeedPagePayload {
  ok?: boolean;
  store_id?: string;
  channel?: string;
  thread_root_id?: string;
  root?: StoreNode;
  posts?: StoreNode[];
  replies?: StoreNode[];
  edges?: StoreEdge[];
  node_tags?: NodeTagLink[];
  has_more?: boolean;
  next_cursor?: FeedCursor | null;
}

interface ImpBarRollupItem {
  kind: string;
  id?: string;
  title?: string;
  spec?: Record<string, unknown>;
  className?: string;
}

interface ImpBarApi {
  mountRollup: (
    container: HTMLElement,
    items: ImpBarRollupItem[],
    ctx: TmuxWidgetContext,
    opts?: { preserveDom?: boolean },
  ) => void;
  mkBtn: (
    label: string,
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ) => HTMLButtonElement;
  svgEl?: (
    paths: Array<Record<string, string>>,
    viewBox?: string,
  ) => SVGSVGElement;
  activateWindow?: (id: string, storeId?: string) => Promise<boolean>;
  refreshWindowBarHosts?: () => void;
  jumpTrail?: (idx: number) => Promise<void>;
}

interface ImpPaneDragContext {
  stage: HTMLElement;
  win: TmuxWindowRef;
  helpers: TmuxStageHelpers;
  onSwapPinned: (winId: string, activeId: string, companionId: string) => void;
  onRequestRerender: () => void;
}

interface ImpPaneDragApi {
  bindStage: (stage: HTMLElement) => void;
  syncContext: (ctx: ImpPaneDragContext) => void;
  isDragging: () => boolean;
  isActive: () => boolean;
  cancelPending: () => void;
  deferRender: () => void;
}

interface PluginOmniboxObjectView {
  id: string;
  plugin: string;
  source_id: string;
  source_title?: string;
  title: string;
  subtitle?: string;
  description?: string;
  kind: string;
  prefix?: string;
  mention?: string;
  action_kind?: string;
  target?: string;
  method?: string;
  payload?: unknown;
  aliases?: string[];
  keywords?: string[];
  default_enabled?: boolean;
}

type OmniboxSourceCategory = 'commands' | 'objects' | 'views';

interface OmniboxSourceDescriptor {
  id: string;
  label: string;
  category: OmniboxSourceCategory;
  plugin?: string;
  description?: string;
  explicitPrefix?: string;
  defaultEnabled: boolean;
  enabled: boolean;
  categoryEnabled: boolean;
  pluginEnabled: boolean;
}

interface OmniboxSourcesApi {
  listSources: () => OmniboxSourceDescriptor[];
  isSourceEnabled: (id: string) => boolean;
  setSourceEnabled: (id: string, enabled: boolean) => void;
  isCategoryEnabled: (cat: OmniboxSourceCategory) => boolean;
  setCategoryEnabled: (cat: OmniboxSourceCategory, enabled: boolean) => void;
  isPluginEnabled: (plugin: string) => boolean;
  setPluginEnabled: (plugin: string, enabled: boolean) => void;
  reset: () => void;
}

interface UiCommandConfig {
  title: string;
  subtitle?: string;
  description?: string;
  plugin?: string;
  category?: string;
  kind?: string;
  target?: string;
  method?: string;
  payload?: unknown;
  shortcut?: string;
  aliases?: string[];
  default_enabled?: boolean;
}

interface CommandContext {
  query: string;
  trimmed: string;
  rawQuery: string;
  tmuxCtx: TmuxWidgetContext | null;
  state: StoreState;
  windowId?: string;
  windowTitle?: string;
  paneId?: string;
  paneKind?: string;
  selectedAgent?: string;
  selectedModel?: string;
  selectedNodeId?: string;
  selectedProjectId?: string;
}

interface CommandItem {
  id?: string;
  kind: string;
  title: string;
  subtitle?: string;
  description?: string;
  badge?: string;
  sourceId?: string;
  plugin?: string;
  category?: OmniboxSourceCategory;
  keywords?: string[];
  aliases?: string[];
  shortcut?: string;
  autocomplete?: string;
  windowId?: string;
  focusNodeId?: string;
  priority?: number;
  run: (ctx: CommandContext) => Promise<boolean | void> | boolean | void;
}

interface CommandProvider {
  id: string;
  label?: string;
  category?: OmniboxSourceCategory;
  plugin?: string;
  defaultEnabled?: boolean;
  explicitPrefix?: string;
  description?: string;
  priority?: number;
  provide: (
    query: string,
    ctx: CommandContext,
  ) => Promise<CommandItem[]> | CommandItem[];
}

interface CommandFallbackUiContext {
  windowId?: string;
  windowTitle?: string;
  paneId?: string;
  paneKind?: string;
  selectedAgent?: string;
  selectedModel?: string;
  selectedNodeId?: string;
  selectedProjectId?: string;
  storePath?: string;
}

interface CommandFallbackContext {
  prompt: string;
  target: string;
  uiContext: CommandFallbackUiContext;
  commandCtx: CommandContext;
}

interface CommandFallbackResult {
  ok: boolean;
  target?: string;
  messageId?: string;
  note?: string;
}

type CommandFallbackHandler = (
  ctx: CommandFallbackContext,
) => Promise<CommandFallbackResult | boolean | void> | CommandFallbackResult | boolean | void;

interface CommandPaletteApi {
  registerCommand: (cmd: CommandItem) => () => void;
  unregisterCommand: (id: string) => boolean;
  registerProvider: (provider: CommandProvider) => () => void;
  unregisterProvider: (id: string) => boolean;
  listCommands: (query?: string, tmuxCtx?: TmuxWidgetContext | null) => Promise<CommandItem[]>;
  runCommand: (idOrQuery: string, tmuxCtx?: TmuxWidgetContext | null) => Promise<boolean>;
  onFallback: (handler: CommandFallbackHandler) => () => void;
  runFallback: (prompt: string, tmuxCtx?: TmuxWidgetContext | null) => Promise<boolean>;
  buildContext: (query: string, tmuxCtx?: TmuxWidgetContext | null) => CommandContext;
  open: () => Promise<void>;
  close: () => Promise<void>;
  toggle: () => Promise<void>;
  sources?: OmniboxSourcesApi;
}

interface ImpCommandPaletteCore {
  api: CommandPaletteApi;
  collectCommands: (
    query: string,
    tmuxCtx?: TmuxWidgetContext | null,
  ) => { syncItems: CommandItem[]; asyncBatch: Promise<CommandItem[]> | null };
  setLatestCtx: (ctx: TmuxWidgetContext | null) => void;
  getLatestCtx: () => TmuxWidgetContext | null;
  resolveFallbackTarget: (ctx: CommandContext) => string;
  buildFallbackContext: (prompt: string, ctx: CommandContext) => CommandFallbackContext;
  buildFallbackItem: (prompt: string, ctx: CommandContext) => CommandItem;
  setDefaultFallback: (handler: CommandFallbackHandler) => void;
  findPaneByKinds: (
    wins: TmuxWindowRef[],
    kinds: string[],
  ) => { win: TmuxWindowRef; pane: TmuxPane } | null;
  saveActiveWindowToStore: (
    ctx: TmuxWidgetContext,
    customTitle?: string,
  ) => Promise<boolean>;
}
