// Views UI wire contracts (zero runtime JS).

import type { FrameHostBridge, FrameProtocol } from '@imp/components/frame';
import type { ImpClient } from '@imp/core/host/client';
import type { ViewportTier } from '@imp/core/layout';
import type {
  JsonObject, JsonValue, MountMode, NavDropSession, NavDropTarget, NavHost,
  NavPinOptions, NavPinResult, NavPinUndo, UiDocument, UiState,
} from '@imp/core/mount';
import type { ReadonlySignal } from '@imp/core/reactive';
import type { InboundSyncEvent, OutboxActionExecutor } from '@imp/core/state';

export type { FrameProtocol, JsonObject, JsonValue, MountMode, UiDocument, ViewportTier };

export type ViewOrigin = 'builtin' | 'plugin' | 'user' | 'workspace_repo';
export type ViewParadigm = 'imp.view@1' | 'imp.doc@1' | 'imp.frame@1' | 'imp.markdown@1' | 'imp.module@1';
export type ViewTrustRing = 'ring1a' | 'ring1b' | 'ring2' | 'ring3a' | 'ring3b';
export type ViewBrowserTrust = 'first-party' | 'sandboxed';
export type ViewSurface = 'inline' | 'split' | 'pane' | 'grid' | 'page' | 'glance';
export type SizeSlot = 'sm' | 'md' | 'lg';
export type PageNavMode = 'primary' | 'actions' | 'none';
export type ViewPageLayout = 'pane' | 'split';
export type ViewClassLifecycle = 'active' | 'deprecated' | 'trashed' | 'deleted';
export type ViewInstanceLifecycle = 'constructing' | 'active' | 'soft_closed' | 'closed';
export type UpgradePolicy = 'follow_latest' | 'pin_version';
export type ParamType = 'string' | 'number' | 'boolean' | 'string_list';
export type ParamMigrationOp = 'rename' | 'set_default' | 'drop' | 'map_value';
export type RollupAgg = 'count' | 'sum' | 'avg' | 'min' | 'max' | 'pct';
export type ViewRecordLifecycle = 'active' | 'trashed';
export type ViewTriggerScope = 'class' | 'instance';
export type ViewTriggerSleepReason = 'idle_no_attachments' | 'soft_closed' | 'class_trashed' | 'manual_pause';
export type InstanceDeletionPolicy = 'block_if_active' | 'detach_snapshot' | 'cascade_remove';
export type DataDeletionPolicy = 'retain' | 'export_then_purge' | 'trash_then_purge' | 'purge_now';
export type WorkbenchScope = 'personal' | 'shared';
export type SharedSourceKind = 'nodes' | 'table' | 'edges' | 'markdown' | 'rpc' | 'events';
export type MirrorSyncState = 'disabled' | 'in_sync' | 'missing_on_disk' | 'drifted_on_disk';
export type ViewsCatalogTab = 'catalog' | 'dashboard';
export type ViewsHostTab = 'preview' | 'configure' | 'inspect';

export interface ViewCapabilityManifest {
  readonly capabilities: readonly string[];
  readonly reads?: readonly string[];
  readonly writes?: readonly string[];
  readonly tainted?: boolean;
}

export interface ViewParamDef {
  readonly type: ParamType;
  readonly default?: JsonValue;
  readonly required?: boolean;
  readonly enum?: readonly JsonValue[];
  readonly min?: number;
  readonly max?: number;
  readonly url?: boolean;
  readonly label?: string;
  readonly description?: string;
}

export interface SharedSourceRef {
  readonly kind: SharedSourceKind;
  readonly tags?: readonly string[];
  readonly table?: string;
  readonly edge_kind?: string;
  readonly path?: string;
  readonly endpoint?: string;
  readonly store_id?: string;
  readonly description?: string;
}

export interface OwnedCollectionSpec {
  readonly name: string;
  readonly schema_version: number;
  readonly fields: Readonly<Record<string, JsonValue>>;
  readonly max_rows?: number;
  readonly read_lens?: string;
  readonly description?: string;
}

export interface OwnedPathSpec {
  readonly path: string;
  readonly description?: string;
}

export interface OwnedDataSpec {
  readonly store_id?: string;
  readonly record_collections?: readonly OwnedCollectionSpec[];
  readonly owned_tables?: readonly string[];
  readonly markdown_paths?: readonly OwnedPathSpec[];
  readonly annotations_enabled?: boolean;
  readonly saved_filters_enabled?: boolean;
}

export interface DataOwnershipSpec {
  readonly shared_reads: readonly SharedSourceRef[];
  readonly owned_data?: OwnedDataSpec;
  readonly ephemeral_keys?: readonly string[];
}

export interface ViewConfirmSpec {
  readonly title: string;
  readonly summary: string;
  readonly blast_radius: string;
  readonly confirm_label: string;
  readonly cancel_label?: string;
  readonly tone?: string;
  readonly require_match?: string;
}

export interface GridPlacement {
  readonly col?: number;
  readonly row?: number;
  readonly col_span: number;
  readonly row_span: number;
}

export interface ViewLayoutDelta {
  readonly splitSizes?: Readonly<Record<string, readonly JsonValue[]>>;
  readonly collapsed?: Readonly<Record<string, readonly boolean[]>>;
  readonly pinned?: Readonly<Record<string, string>>;
  readonly floatRects?: Readonly<Record<string, JsonObject>>;
  readonly pinnedTabs?: Readonly<Record<string, readonly string[]>>;
  readonly zoomedPaneId?: string;
  readonly mutations?: readonly JsonObject[];
  readonly grid?: GridPlacement;
  readonly split_ratio?: number;
  readonly order?: number;
}

export type ViewPerTierLayoutDeltas = Partial<Readonly<Record<ViewportTier, ViewLayoutDelta>>>;

export interface ViewPageSplitSpec {
  readonly ratios: readonly [number, number];
  readonly min_sizes_px: readonly [number, number];
  readonly persist_key: string;
  readonly allow_swap_float: boolean;
  readonly drawer_below_px: number;
  readonly stack_below_px: number;
}

export interface ViewPageOfflineSpec {
  readonly node_tag_tiers?: readonly (readonly string[])[];
  readonly row_table_tiers?: readonly (readonly string[])[];
  readonly row_budget_pct: number;
  readonly edge_budget_pct: number;
}

export interface ViewPageAliasSpec {
  readonly id: string;
  readonly params?: Readonly<Record<string, string>>;
  readonly title?: string;
  readonly slash?: string;
}

export type ViewAuxContext = 'hover' | 'glance' | 'inline';
export type ViewAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface ViewPageAuxSpec {
  readonly id: string;
  readonly title?: string;
  readonly description?: string;
  readonly contexts: readonly ViewAuxContext[];
  readonly paradigm: 'imp.view@1' | 'imp.doc@1' | 'imp.module@1';
  readonly block?: string;
  readonly spec_ref?: string;
  readonly spec_url?: string;
  readonly size_slot: 'sm' | 'md';
  readonly max_rows: number;
  readonly capabilities?: readonly string[];
  readonly tainted?: boolean;
}

export interface ViewsAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline' | 'error';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: ViewAuxTone;
  readonly rows?: readonly {
    readonly key: string;
    readonly label: string;
    readonly subtitle?: string;
    readonly value?: string;
    readonly badge?: string;
    readonly tone?: ViewAuxTone;
    readonly params?: Readonly<Record<string, string>>;
  }[];
  readonly emptyText?: string;
  readonly meta?: string;
  readonly actionLabel: string;
}

export interface ViewsAuxRenderContext {
  readonly signal: AbortSignal;
  readonly update: (snapshot: ViewsAuxViewSnapshot | null) => void;
}

export interface ViewPageSpec {
  readonly page_id: string;
  readonly nav: PageNavMode;
  readonly nav_order: number;
  readonly nav_widget?: string;
  readonly default_priority: number;
  readonly layout: ViewPageLayout;
  readonly widget?: string;
  readonly detail_widget?: string;
  readonly detail_title?: string;
  readonly detail_param?: string;
  readonly frame_url?: string;
  readonly detail_frame_url?: string;
  readonly split?: ViewPageSplitSpec;
  readonly params?: readonly string[];
  readonly param_defaults?: Readonly<Record<string, string>>;
  readonly scope_param?: string;
  readonly filter_params?: readonly string[];
  readonly keep_inactive_filters?: boolean;
  readonly unwind_params?: readonly string[];
  readonly slash?: string;
  readonly slash_arg_param?: string;
  readonly omnibox?: boolean;
  readonly focus?: boolean;
  readonly search_placeholder?: string;
  readonly block_offline?: string;
  readonly representations?: readonly string[];
  readonly offline?: ViewPageOfflineSpec;
  readonly aliases?: readonly ViewPageAliasSpec[];
  readonly aux_views?: readonly ViewPageAuxSpec[];
}

export interface ViewClassBody {
  readonly id: string;
  readonly slug: string;
  readonly title: string;
  readonly description: string;
  readonly icon: string;
  readonly origin: ViewOrigin;
  readonly plugin?: string;
  readonly paradigm: ViewParadigm;
  readonly class_version: number;
  readonly lkg_version: number;
  readonly prev_version?: number;
  readonly staged_version?: number;
  readonly spec: JsonObject;
  readonly spec_sha256: string;
  readonly disk_mirror_path?: string;
  readonly params_schema: Readonly<Record<string, ViewParamDef>>;
  readonly param_migrations?: readonly ParamMigration[];
  readonly capabilities: ViewCapabilityManifest;
  readonly granted_manifest: ViewCapabilityManifest;
  readonly data_ownership: DataOwnershipSpec;
  readonly federated_store_badge?: boolean;
  readonly page?: ViewPageSpec;
  readonly supported_surfaces: readonly ViewSurface[];
  readonly default_size_slot: SizeSlot;
  readonly ring: ViewTrustRing;
  readonly trust: ViewBrowserTrust;
  readonly tainted: boolean;
  readonly lifecycle: ViewClassLifecycle;
  readonly trash_expires_ms?: number;
  readonly deletion_journal_id?: string;
}

export interface ViewRevisionBody {
  readonly id: string;
  readonly class_id: string;
  readonly slug: string;
  readonly version: number;
  readonly paradigm: ViewParadigm;
  readonly spec: JsonObject;
  readonly spec_sha256: string;
  readonly params_schema: Readonly<Record<string, ViewParamDef>>;
  readonly param_migrations?: readonly ParamMigration[];
  readonly capabilities: ViewCapabilityManifest;
  readonly data_ownership: DataOwnershipSpec;
  readonly staged: boolean;
  readonly summary?: string;
  readonly created_by: string;
  readonly created_at_ms: number;
}

export interface ViewPlacement {
  readonly workbench_id: string;
  readonly workbench_scope?: WorkbenchScope;
  readonly container_id?: string;
  readonly page_slug?: string;
  readonly page_nav?: PageNavMode;
  readonly order: number;
  readonly grid?: GridPlacement;
  readonly split_ratio?: number;
  readonly size_slot: SizeSlot;
  readonly pinned: boolean;
  readonly tier_deltas?: ViewPerTierLayoutDeltas;
}

export interface ParamMigration {
  readonly from_version: number;
  readonly to_version: number;
  readonly op: ParamMigrationOp;
  readonly param: string;
  readonly to_param?: string;
  readonly default_value?: JsonValue;
  readonly value_map?: Readonly<Record<string, JsonValue>>;
}

export interface FrameSelectionRef {
  readonly id: string;
  readonly kind?: string;
  readonly label?: string;
  readonly field?: string;
  readonly value?: JsonValue;
}

export interface StagedWideningDiff {
  readonly staged_version: number;
  readonly base_version: number;
  readonly prev_paradigm: ViewParadigm;
  readonly staged_paradigm: ViewParadigm;
  readonly before_capabilities: ViewCapabilityManifest;
  readonly after_capabilities: ViewCapabilityManifest;
  readonly widened_capabilities: readonly string[];
  readonly added_sources?: readonly string[];
  readonly summary?: string;
  readonly created_by: string;
  readonly created_at_ms: number;
  readonly confirm: ViewConfirmSpec;
}

export interface ParamLinkBinding {
  readonly from_instance?: string;
  readonly source_key: string;
  readonly target_instance?: string;
  readonly target_param: string;
}

export interface DetachedSnapshot {
  readonly captured_at_ms: number;
  readonly source_class_id: string;
  readonly source_class_version: number;
  readonly badge: string;
  readonly frozen_document: JsonObject;
}

export interface ViewInstanceBody {
  readonly id: string;
  readonly class_id: string;
  readonly block_id?: string;
  readonly title_override?: string;
  readonly upgrade_policy: UpgradePolicy;
  readonly pinned_class_version?: number;
  readonly migration_notice?: string;
  readonly surface: ViewSurface;
  readonly placement: ViewPlacement;
  readonly param_values: JsonObject;
  readonly filter_state: JsonObject;
  readonly link_bindings?: readonly ParamLinkBinding[];
  readonly selection?: Readonly<Record<string, readonly FrameSelectionRef[]>>;
  readonly detached_snapshot?: DetachedSnapshot;
  readonly lifecycle: ViewInstanceLifecycle;
  readonly soft_close_expires_ms?: number;
}

export interface ViewClassRecord {
  readonly node_version: number;
  readonly owner: string;
  readonly updated_at_ms: number;
  readonly class: ViewClassBody;
}

export interface ViewInstanceRecord {
  readonly node_version: number;
  readonly owner: string;
  readonly updated_at_ms: number;
  readonly instance: ViewInstanceBody;
  readonly follows_selection_of?: string;
}

export interface ViewDiagnostic {
  readonly path: string;
  readonly code: string;
  readonly message: string;
  readonly hint?: string;
  readonly severity: string;
}

export interface LiveInstanceImpact {
  readonly id: string;
  readonly owner: string;
  readonly surface: ViewSurface;
  readonly workbench_id: string;
  readonly workbench_scope: WorkbenchScope;
  readonly pinned: boolean;
  readonly lifecycle: ViewInstanceLifecycle;
  readonly page_slug?: string;
}

export interface OwnedDataSummary {
  readonly view_records: number;
  readonly view_annotations: number;
  readonly view_saved_filters: number;
  readonly view_rollups: number;
  readonly view_revisions: number;
  readonly estimated_bytes: number;
  readonly markdown_paths: readonly string[];
  readonly disk_mirror_path?: string;
}

export interface CrossAppImpactSummary {
  readonly tagged_node_count: number;
  readonly tag_attachment_count: number;
  readonly affected_tags?: readonly string[];
  readonly sibling_link_count: number;
  readonly overlay_instance_ref_count: number;
}

export interface ClassDeletionPlan {
  readonly class_id: string;
  readonly slug: string;
  readonly class_version: number;
  readonly node_version: number;
  readonly origin: ViewOrigin;
  readonly ring: ViewTrustRing;
  readonly door: string;
  readonly plan_hash: string;
  readonly instance_policy: InstanceDeletionPolicy;
  readonly data_policy: DataDeletionPolicy;
  readonly live_instances: readonly LiveInstanceImpact[];
  readonly owned_triggers: readonly string[];
  readonly owned_data_summary: OwnedDataSummary;
  readonly cross_app_impact?: CrossAppImpactSummary;
  readonly shared_reads_untouched: readonly SharedSourceRef[];
  readonly registered_surfaces: readonly string[];
  readonly trash_path?: string;
  readonly trash_expires_ms?: number;
  readonly export_path?: string;
  readonly confirm: ViewConfirmSpec;
}

export interface ViewClassListResp {
  readonly classes: readonly ViewClassRecord[];
  readonly truncated: boolean;
}

export interface ViewClassGetResp {
  readonly record: ViewClassRecord;
  readonly active_spec: JsonObject;
  readonly active_spec_sha256: string;
  readonly active_version: number;
  readonly mirror_state: MirrorSyncState;
  readonly staged_diff?: StagedWideningDiff;
  readonly revisions?: readonly ViewRevisionBody[];
}

export interface ViewClassApproveStagedReq {
  readonly class_id: string;
  readonly staged_version: number;
  readonly reject?: boolean;
  readonly offline?: boolean;
  readonly expected_version?: number;
}

export interface ViewClassApproveStagedResp {
  readonly record: ViewClassRecord;
  readonly approved: boolean;
  readonly rejected: boolean;
  readonly applied_version: number;
  readonly widened_capabilities?: readonly string[];
  readonly migrated_instance_ids?: readonly string[];
  readonly lkg_pinned_instance_ids?: readonly string[];
}

export interface ViewClassSaveReq {
  readonly slug: string;
  readonly title: string;
  readonly description?: string;
  readonly icon?: string;
  readonly origin?: ViewOrigin;
  readonly plugin?: string;
  readonly paradigm?: ViewParadigm;
  readonly spec: JsonObject;
  readonly params_schema?: Readonly<Record<string, ViewParamDef>>;
  readonly param_migrations?: readonly ParamMigration[];
  readonly capabilities?: ViewCapabilityManifest;
  readonly data_ownership?: DataOwnershipSpec;
  readonly federated_store_badge?: boolean;
  readonly supported_surfaces?: readonly ViewSurface[];
  readonly default_size_slot?: SizeSlot;
  readonly tainted?: boolean;
  readonly deprecated?: boolean;
  readonly approve_widening?: boolean;
  readonly summary?: string;
  readonly expected_version?: number;
}

export interface ViewClassSaveResp {
  readonly record: ViewClassRecord;
  readonly created: boolean;
  readonly staged_for_approval: boolean;
  readonly widened_capabilities?: readonly string[];
  readonly migrated_instance_ids?: readonly string[];
  readonly lkg_pinned_instance_ids?: readonly string[];
  readonly warnings?: readonly ViewDiagnostic[];
}

export interface ViewClassForkReq {
  readonly source_class_id: string;
  readonly source_version?: number;
  readonly new_slug: string;
  readonly title?: string;
  readonly description?: string;
  readonly rebind_instance_id?: string;
  readonly rebind_expected_version?: number;
}

export interface ViewClassForkResp {
  readonly record: ViewClassRecord;
  readonly rebound_instance?: ViewInstanceRecord;
}

export interface ViewClassRevertReq {
  readonly class_id: string;
  readonly target_version?: number;
  readonly summary?: string;
  readonly expected_version?: number;
}

export interface ViewClassRevertResp {
  readonly record: ViewClassRecord;
  readonly reverted_to_version: number;
}

export interface ViewClassDeletePlanReq {
  readonly class_id: string;
  readonly instance_policy?: InstanceDeletionPolicy;
  readonly data_policy?: DataDeletionPolicy;
  readonly trash_ttl_ms?: number;
}

export interface ViewClassDeleteReq {
  readonly class_id: string;
  readonly plan_hash: string;
  readonly instance_policy?: InstanceDeletionPolicy;
  readonly data_policy?: DataDeletionPolicy;
  readonly confirm_slug?: string;
  readonly trash_ttl_ms?: number;
  readonly include_other_principals?: boolean;
  readonly offline?: boolean;
  readonly tainted?: boolean;
  readonly expected_version?: number;
}

export interface ViewClassDeleteResp {
  readonly class_id: string;
  readonly slug: string;
  readonly lifecycle: ViewClassLifecycle;
  readonly journal_id: string;
  readonly journal_phase: string;
  readonly instance_policy: InstanceDeletionPolicy;
  readonly data_policy: DataDeletionPolicy;
  readonly detached_instance_ids: readonly string[];
  readonly cascaded_instance_ids: readonly string[];
  readonly orphaned_owned_node_ids: readonly string[];
  readonly trashed_owned_node_ids: readonly string[];
  readonly purged_owned_node_ids: readonly string[];
  readonly reaped_trigger_ids: readonly string[];
  readonly cleaned_tag_node_ids?: readonly string[];
  readonly pruned_link_instance_ids?: readonly string[];
  readonly deregistered_surfaces: readonly string[];
  readonly shared_reads_untouched: readonly SharedSourceRef[];
  readonly trash_path?: string;
  readonly trash_expires_ms?: number;
  readonly export_path?: string;
}

export interface ViewClassRestoreResp {
  readonly record: ViewClassRecord;
  readonly restored_owned_node_ids: readonly string[];
  readonly restored_tag_node_ids?: readonly string[];
  readonly restored_files: readonly string[];
}

export interface ViewInstanceListResp {
  readonly instances: readonly ViewInstanceRecord[];
  readonly truncated: boolean;
}

export interface ViewInstanceCreateReq {
  readonly class_id: string;
  readonly clone_from_instance_id?: string;
  readonly title_override?: string;
  readonly upgrade_policy?: UpgradePolicy;
  readonly pinned_class_version?: number;
  readonly surface?: ViewSurface;
  readonly workbench_id: string;
  readonly workbench_scope?: WorkbenchScope;
  readonly container_id?: string;
  readonly page_slug?: string;
  readonly page_nav?: PageNavMode;
  readonly order?: number;
  readonly grid?: GridPlacement;
  readonly size_slot?: SizeSlot;
  readonly pinned?: boolean;
  readonly tier_deltas?: ViewPerTierLayoutDeltas;
  readonly param_values?: JsonObject;
  readonly filter_state?: JsonObject;
  readonly link_bindings?: readonly ParamLinkBinding[];
  readonly follows_selection_of?: string;
}

export interface ViewInstanceUpdateReq {
  readonly instance_id: string;
  readonly title_override?: string;
  readonly clear_title_override?: boolean;
  readonly upgrade_policy?: UpgradePolicy;
  readonly pinned_class_version?: number;
  readonly param_values?: JsonObject;
  readonly filter_state?: JsonObject;
  readonly link_bindings?: readonly ParamLinkBinding[];
  readonly follows_selection_of?: string;
  readonly clear_follows_selection?: boolean;
  readonly apply_migrations?: boolean;
  readonly rebind_class_id?: string;
  readonly expected_version?: number;
}

export interface ViewInstanceSelectReq {
  readonly instance_id: string;
  readonly selection?: readonly FrameSelectionRef[];
  readonly clear?: boolean;
  readonly expected_version?: number;
}

export interface ViewInstanceSelectResp {
  readonly record: ViewInstanceRecord;
  readonly principal: string;
  readonly selection: readonly FrameSelectionRef[];
  readonly follower_instance_ids?: readonly string[];
}

export interface ViewAnnotationBody {
  readonly id: string;
  readonly class_id: string;
  readonly instance_id?: string;
  readonly target_id: string;
  readonly note?: string;
  readonly starred?: boolean;
  readonly labels?: readonly string[];
  readonly lifecycle: ViewRecordLifecycle;
  readonly trash_expires_ms?: number;
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
}

export interface ViewAnnotationItem {
  readonly node_version: number;
  readonly owner: string;
  readonly annotation: ViewAnnotationBody;
}

export interface ViewAnnotationListReq {
  readonly class_id: string;
  readonly instance_id?: string;
  readonly target_id?: string;
  readonly starred_only?: boolean;
  readonly include_orphaned?: boolean;
  readonly limit?: number;
}

export interface ViewAnnotationListResp {
  readonly annotations: readonly ViewAnnotationItem[];
  readonly total_class_annotations: number;
  readonly truncated: boolean;
}

export interface ViewAnnotationSaveReq {
  readonly class_id: string;
  readonly instance_id?: string;
  readonly annotation_id?: string;
  readonly target_id: string;
  readonly note?: string;
  readonly starred?: boolean;
  readonly labels?: readonly string[];
  readonly expected_version?: number;
}

export interface ViewAnnotationSaveResp {
  readonly item: ViewAnnotationItem;
  readonly created: boolean;
}

export interface ViewAnnotationDeleteReq {
  readonly class_id: string;
  readonly annotation_id: string;
  readonly expected_version?: number;
}

export interface ViewAnnotationDeleteResp {
  readonly annotation_id: string;
  readonly deleted: boolean;
}

export interface ViewSavedFilterBody {
  readonly id: string;
  readonly class_id: string;
  readonly instance_id?: string;
  readonly name: string;
  readonly filters: JsonObject;
  readonly param_values?: JsonObject;
  readonly pinned?: boolean;
  readonly lifecycle: ViewRecordLifecycle;
  readonly trash_expires_ms?: number;
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
}

export interface ViewSavedFilterItem {
  readonly node_version: number;
  readonly owner: string;
  readonly saved_filter: ViewSavedFilterBody;
}

export interface ViewSavedFilterListReq {
  readonly class_id: string;
  readonly instance_id?: string;
  readonly include_orphaned?: boolean;
  readonly limit?: number;
}

export interface ViewSavedFilterListResp {
  readonly saved_filters: readonly ViewSavedFilterItem[];
  readonly total_class_saved_filters: number;
  readonly truncated: boolean;
}

export interface ViewSavedFilterSaveReq {
  readonly class_id: string;
  readonly instance_id?: string;
  readonly filter_id?: string;
  readonly name: string;
  readonly filters: JsonObject;
  readonly param_values?: JsonObject;
  readonly pinned?: boolean;
  readonly expected_version?: number;
}

export interface ViewSavedFilterSaveResp {
  readonly item: ViewSavedFilterItem;
  readonly created: boolean;
}

export interface ViewSavedFilterDeleteReq {
  readonly class_id: string;
  readonly filter_id: string;
  readonly expected_version?: number;
}

export interface ViewSavedFilterDeleteResp {
  readonly filter_id: string;
  readonly deleted: boolean;
}

export interface RollupMetricSpec {
  readonly id: string;
  readonly agg: RollupAgg;
  readonly path?: string;
  readonly match_value?: JsonValue;
  readonly unit?: string;
}

export interface RollupSourceQuery {
  readonly tags: readonly string[];
  readonly any_tags?: readonly string[];
  readonly exclude_tags?: readonly string[];
  readonly owner?: string;
  readonly group_by?: string;
  readonly bucket_ms?: number;
  readonly limit: number;
  readonly metrics?: readonly RollupMetricSpec[];
}

export interface ViewRollupBody {
  readonly id: string;
  readonly class_id: string;
  readonly instance_id?: string;
  readonly name: string;
  readonly source_query: RollupSourceQuery;
  readonly grain?: string;
  readonly rows: readonly JsonObject[];
  readonly source_row_count: number;
  readonly as_of_seq: number;
  readonly as_of_ms: number;
  readonly source_uri?: string;
  readonly etag?: string;
  readonly lifecycle: ViewRecordLifecycle;
  readonly trash_expires_ms?: number;
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
}

export interface ViewRollupItem {
  readonly node_version: number;
  readonly owner: string;
  readonly rollup: ViewRollupBody;
}

export interface ViewRollupListReq {
  readonly class_id: string;
  readonly instance_id?: string;
  readonly include_orphaned?: boolean;
  readonly limit?: number;
}

export interface ViewRollupListResp {
  readonly rollups: readonly ViewRollupItem[];
  readonly total_class_rollups: number;
  readonly truncated: boolean;
}

export interface ViewRollupSaveReq {
  readonly class_id: string;
  readonly instance_id?: string;
  readonly rollup_id?: string;
  readonly name: string;
  readonly source_query: RollupSourceQuery;
  readonly grain?: string;
  readonly rows?: readonly JsonObject[];
  readonly source_uri?: string;
  readonly etag?: string;
  readonly expected_version?: number;
}

export interface ViewRollupSaveResp {
  readonly item: ViewRollupItem;
  readonly created: boolean;
}

export interface ViewRollupDeleteReq {
  readonly class_id: string;
  readonly rollup_id: string;
  readonly expected_version?: number;
}

export interface ViewRollupDeleteResp {
  readonly rollup_id: string;
  readonly deleted: boolean;
}

export interface ViewTriggerBudget {
  readonly min_interval_ms: number;
  readonly max_runs_per_day: number;
  readonly max_tokens_per_run: number;
}

export interface ViewTriggerItem {
  readonly trigger_id: string;
  readonly owner_node_id: string;
  readonly scope: ViewTriggerScope;
  readonly class_id: string;
  readonly instance_id?: string;
  readonly name: string;
  readonly tenant_id: string;
  readonly status: string;
  readonly sleeping: boolean;
  readonly sleep_reason?: ViewTriggerSleepReason;
  readonly keep_alive_detached: boolean;
  readonly active_attachments: number;
  readonly budget: ViewTriggerBudget;
  readonly every_secs: number;
  readonly cron?: string;
  readonly source_uri?: string;
  readonly etag?: string;
  readonly as_of_ms?: number;
  readonly node_version: number;
  readonly owner: string;
}

export interface ViewTriggerListReq {
  readonly class_id?: string;
  readonly instance_id?: string;
  readonly limit?: number;
}

export interface ViewTriggerListResp {
  readonly triggers: readonly ViewTriggerItem[];
  readonly truncated: boolean;
}

export interface ViewTriggerSaveReq {
  readonly class_id: string;
  readonly instance_id?: string;
  readonly name: string;
  readonly tenant_id?: string;
  readonly every_secs?: number;
  readonly cron?: string;
  readonly prompt?: string;
  readonly cmd?: string;
  readonly budget: ViewTriggerBudget;
  readonly keep_alive_detached?: boolean;
  readonly paused?: boolean;
  readonly source_uri?: string;
  readonly etag?: string;
  readonly as_of_ms?: number;
  readonly expected_version?: number;
}

export interface ViewTriggerSaveResp {
  readonly item: ViewTriggerItem;
  readonly created: boolean;
}

export interface ViewTriggerPresenceReq {
  readonly instance_id: string;
  readonly client_id: string;
  readonly subscribed: boolean;
  readonly lease_ttl_ms?: number;
}

export interface ViewTriggerPresenceResp {
  readonly instance_id: string;
  readonly class_id: string;
  readonly woke_trigger_ids: readonly string[];
  readonly slept_trigger_ids: readonly string[];
  readonly triggers: readonly ViewTriggerItem[];
}

export interface ViewTriggerDeleteReq {
  readonly trigger_id: string;
  readonly class_id?: string;
  readonly instance_id?: string;
  readonly expected_version?: number;
}

export interface ViewTriggerDeleteResp {
  readonly trigger_id: string;
  readonly deleted: boolean;
}

export interface ViewInstanceMoveReq {
  readonly instance_id: string;
  readonly surface?: ViewSurface;
  readonly workbench_id?: string;
  readonly workbench_scope?: WorkbenchScope;
  readonly container_id?: string;
  readonly clear_container_id?: boolean;
  readonly page_slug?: string;
  readonly page_nav?: PageNavMode;
  readonly order?: number;
  readonly grid?: GridPlacement;
  readonly clear_grid?: boolean;
  readonly split_ratio?: number;
  readonly size_slot?: SizeSlot;
  readonly pinned?: boolean;
  readonly tier_deltas?: ViewPerTierLayoutDeltas;
  readonly clear_tier?: ViewportTier;
  readonly expected_version?: number;
}

export interface ViewInstanceMoveResp {
  readonly record: ViewInstanceRecord;
  readonly registered_page_slug?: string;
  readonly deregistered_page_slug?: string;
}

export interface ViewInstanceDeleteReq {
  readonly instance_id: string;
  readonly undoable_ttl_ms?: number;
  readonly force_close?: boolean;
  readonly restore?: boolean;
  readonly expected_version?: number;
}

export interface ViewInstanceDeleteResp {
  readonly record: ViewInstanceRecord;
  readonly paused_trigger_ids: readonly string[];
  readonly reaped_trigger_ids: readonly string[];
  readonly deregistered_page_slug?: string;
  readonly cleaned_tag_node_ids?: readonly string[];
  readonly pruned_link_instance_ids?: readonly string[];
  readonly detached_overlay_ids?: readonly string[];
  readonly restored_tag_node_ids?: readonly string[];
  readonly restored_link_instance_ids?: readonly string[];
}

export interface ViewClassRequestReq {
  readonly body: string;
  readonly channel?: string;
  readonly source_view?: string;
}

export interface ViewClassRequestResp {
  readonly ok?: boolean;
  readonly status?: string;
  readonly error?: string;
  readonly deduped?: boolean;
  readonly store_id?: string;
  readonly message?: { readonly id?: string; readonly version?: number };
}

export interface ViewRenderReq {
  readonly class_id?: string;
  readonly instance_id?: string;
  readonly version?: number;
  readonly mode?: MountMode;
  readonly params?: string;
}

export interface ViewRenderResp {
  readonly paradigm: ViewParadigm;
  readonly spec_sha256: string;
  readonly version: number;
  readonly tainted: boolean;
  readonly ui_document?: UiDocument;
  readonly markdown?: string;
  readonly title?: string;
  readonly empty_label?: string;
  readonly protocol?: FrameProtocol;
  readonly src_module?: string;
  readonly src_url?: string;
  readonly src_html?: string;
  readonly frozen?: boolean;
}

export interface ViewsCachedPayload {
  readonly v: 2;
  readonly saved_at_ms: number;
  readonly classes: readonly ViewClassRecord[];
  readonly instances: readonly ViewInstanceRecord[];
  readonly rendered: Readonly<Record<string, ViewRenderResp>>;
  readonly details: Readonly<Record<string, ViewClassGetResp>>;
}

export interface ViewsCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName?: string;
}

export type ViewsStoreDeltaEvent = Extract<InboundSyncEvent, { readonly kind: 'delta' | 'resync' }>;
export type ViewsSubscribeStoreDelta = (
  listener: (ev: ViewsStoreDeltaEvent) => void,
  signal?: AbortSignal,
) => () => void;

export interface ViewsOfflineCacheLike {
  readonly partition?: ViewsCachePartition;
  peekPage?<T = JsonValue>(
    key: string,
    opts?: {
      readonly allowStale?: boolean;
      readonly instanceId?: string;
      readonly principalHash?: string;
      readonly storeId?: string;
    },
  ): { readonly payload: T; readonly stale?: boolean } | null;
  getPage<T = JsonValue>(key: string): Promise<{ readonly payload: T; readonly stale?: boolean } | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'feed' | 'thread' | 'tasks' | 'snap';
    readonly payload: JsonValue;
    readonly asOfSeq?: number;
    readonly pinned?: 0 | 1;
    readonly stale?: boolean;
  }): Promise<boolean>;
  deletePage?(key: string): Promise<void>;
  clearMemory?(): void;
  handleAuthRequired?(): Promise<void>;
}

export type ViewsHttpClient = Pick<ImpClient, 'fetch' | 'json' | 'resolveUrl' | 'baseUrl'>;

export type { NavDropSession, NavDropTarget, NavPinOptions, NavPinUndo };
export type ViewsNavPinResult = NavPinResult;
export type ViewsNavHost = NavHost;

export interface ViewsWidgetHost {
  readonly client?: ViewsHttpClient;
  readonly signal?: AbortSignal;
  readonly document?: Document;
  readonly view?: ReadonlySignal<string>;
  readonly state?: UiState;
  readonly offlineCache?: ViewsOfflineCacheLike | null;
  readonly prefetch?: import('@imp/core/prefetch').PrefetchScheduler;
  readonly subscribeScopedDelta?: import('@imp/core/widgets').SubscribeScopedDelta;
  readonly frameBridge?: FrameHostBridge;
  readonly subscribeStoreDelta?: ViewsSubscribeStoreDelta;
  readonly getStoreId?: () => string;
  readonly getChannel?: () => string | undefined;
  readonly getSetting?: (path: string) => unknown;
  readonly getViewerUserName?: () => string;
  readonly navigate?: (params: Record<string, unknown>, opts?: { readonly replace?: boolean }) => void;
  readonly refreshPages?: () => Promise<void>;
  readonly nav?: ViewsNavHost;
  readonly mountAuxView?: (
    container: HTMLElement,
    pageId: string,
    context: ViewAuxContext,
    opts?: { readonly signal?: AbortSignal; readonly hideFooter?: boolean },
  ) => () => void;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, sig?: AbortSignal) => () => void;
}
