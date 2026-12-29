// Views UI wire contracts and Direct-Store (/api/v1/*) Option B adapter.

import type { FrameHostBridge, FrameProtocol } from '@imp/components/frame';
import { dispatchCommand } from '@imp/core/commands';
import { type Capability, clampTaintedManifest, isReadOnlyCapability } from '@imp/core/doors';
import type { ImpClient } from '@imp/core/host/client';
import type { CommitOp, Handle, NodeRecord, Precondition } from '@imp/core/idb';
import type { ViewportTier } from '@imp/core/layout';
import type {
  DeclarativeCommand, JsonObject, JsonValue, MountMode, NavDropSession, NavDropTarget, NavHost,
  NavPinOptions, NavPinResult, NavPinUndo, QuerySpec, UiDocument, UiNode, UiState,
} from '@imp/core/mount';
import type { ReadonlySignal } from '@imp/core/reactive';
import type {
  CommitBadge, InboundSyncEvent, OpProbeResult, OutboxActionExecutor, OutboxEntry, StateController,
  SyncTransport, TransportCommitResult,
} from '@imp/core/state';

export type { CommitBadge, FrameProtocol, JsonObject, JsonValue, MountMode, OutboxEntry, UiDocument, ViewportTier };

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

export interface ViewSpaceItemMeta {
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
}

export interface ViewsDegradedStore {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly status: 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';
  readonly error?: string;
}

export interface ViewClassRecord extends ViewSpaceItemMeta {
  readonly node_version: number;
  readonly owner: string;
  readonly updated_at_ms: number;
  readonly class: ViewClassBody;
}

export interface ViewInstanceRecord extends ViewSpaceItemMeta {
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

export interface ViewRecordBody {
  readonly id: string;
  readonly class_id: string;
  readonly collection: string;
  readonly schema_version: number;
  readonly data: JsonObject;
  readonly lifecycle: ViewRecordLifecycle;
  readonly trash_expires_ms?: number;
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
}

export interface ViewRecordItem {
  readonly node_version: number;
  readonly owner: string;
  readonly record: ViewRecordBody;
}

export interface ViewRecordListReq {
  readonly class_id: string;
  readonly collection?: string;
  readonly include_orphaned?: boolean;
  readonly limit?: number;
}

export interface ViewRecordListResp {
  readonly records: readonly ViewRecordItem[];
  readonly total_class_rows: number;
  readonly truncated: boolean;
}

export interface ViewRecordSaveReq {
  readonly class_id: string;
  readonly collection: string;
  readonly record_id?: string;
  readonly data: JsonObject;
  readonly expected_version?: number;
}

export interface ViewRecordSaveResp {
  readonly item: ViewRecordItem;
  readonly created: boolean;
  readonly total_class_rows: number;
}

export interface ViewRecordDeleteReq {
  readonly class_id: string;
  readonly record_id: string;
  readonly expected_version?: number;
}

export interface ViewRecordDeleteResp {
  readonly record_id: string;
  readonly deleted: boolean;
}

export type ViewsOpKind =
  | 'inst.create'
  | 'inst.move'
  | 'inst.update'
  | 'inst.select'
  | 'inst.delete'
  | 'ann.save'
  | 'ann.delete'
  | 'sf.save'
  | 'sf.delete'
  | 'rec.save'
  | 'rec.delete';

export type ViewsOutboxState = Pick<
  StateController,
  'sync' | 'outbox' | 'enqueue' | 'cancelQueued' | 'editQueued' | 'resolveConflict' | 'dismissOp' | 'retryNow'
> & {
  readonly registerActionExecutor?: StateController['registerActionExecutor'];
};

export interface ViewsOverlaySnapshot {
  readonly annotations?: readonly ViewAnnotationItem[];
  readonly saved_filters?: readonly ViewSavedFilterItem[];
  readonly records?: readonly ViewRecordItem[];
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
  readonly overlays?: Readonly<Record<string, ViewsOverlaySnapshot>>;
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

export interface ViewsDirectStoreOptions {
  readonly directStore?: boolean;
  readonly transport?: SyncTransport;
  readonly frameBridge?: FrameHostBridge;
  readonly getViewerUserName?: () => string;
}

export interface ViewsWidgetHost extends ViewsDirectStoreOptions {
  readonly client?: ViewsHttpClient;
  readonly signal?: AbortSignal;
  readonly document?: Document;
  readonly view?: ReadonlySignal<string>;
  readonly state?: UiState;
  readonly offlineCache?: ViewsOfflineCacheLike | null;
  readonly prefetch?: import('@imp/core/prefetch').PrefetchScheduler;
  readonly subscribeScopedDelta?: import('@imp/core/widgets').SubscribeScopedDelta;
  readonly subscribeStoreDelta?: ViewsSubscribeStoreDelta;
  readonly getStoreId?: () => string;
  readonly getChannel?: () => string | undefined;
  readonly getSetting?: (path: string) => unknown;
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

export interface ViewsDirectErrorFactory {
  (code: string, message: string, status?: number): Error;
}

interface DirectStoreClientShape {
  read(req: { readonly op: 'read'; readonly read: unknown }, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly data: { readonly result: unknown } }>;
  query(req: unknown, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly data: unknown }>;
  commit(req: { readonly client_op_id?: string; readonly preconditions?: readonly unknown[]; readonly ops: readonly unknown[] }, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly data: Record<string, unknown>; readonly client_op_id: string }>;
  probeOp(clientOpId: string, opts?: { readonly signal?: AbortSignal }): Promise<OpProbeResult>;
}

interface DirectTransportShape extends SyncTransport {
  readonly mode?: string;
  readonly pool?: unknown;
  query?(storeId: string, req: unknown, signal: AbortSignal): Promise<{ readonly data: unknown }>;
  client?(storeId: string): DirectStoreClientShape;
}

const enc = encodeURIComponent;
const isRec = (v: unknown): v is Record<string, unknown> => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
const isArr = Array.isArray;
const strOf = (v: unknown): string => (typeof v === 'string' ? v : '');
const numOf = (v: unknown, fb = 0): number => (typeof v === 'number' && Number.isFinite(v) ? v : fb);

const CACHEABLE_SOURCES = new Set<string>(['nodes', 'table', 'edges', 'markdown']);
const nonCacheableRenders = new WeakSet<object>();

const hasSpecRpc = (spec: unknown): boolean =>
  isRec(spec) && isRec(spec['sources']) && Object.values(spec['sources']).some((s) => isRec(s) && isRec(s['rpc']));

const keySeg = (k: string, pfx: string): string => {
  if (!k.startsWith(pfx)) return '';
  const i = k.indexOf(':', pfx.length);
  return i > pfx.length ? k.slice(pfx.length, i) : '';
};

export function isClassRenderCacheable(c: ViewClassBody | undefined): boolean {
  if (!c) return true;
  if (c.tainted === true || c.ring === 'ring3b' || c.paradigm === 'imp.frame@1' || c.capabilities?.tainted === true || hasSpecRpc(c.spec)) return false;
  const sr = c.data_ownership?.shared_reads;
  return sr === undefined || (isArr(sr) && sr.every((s) => isRec(s) && typeof s['kind'] === 'string' && CACHEABLE_SOURCES.has(s['kind'])));
}

export function isRenderEntryCacheable(
  key: string,
  res: unknown,
  classes: readonly ViewClassRecord[],
  instances: readonly ViewInstanceRecord[],
  details: Readonly<Record<string, ViewClassGetResp>>,
  req?: ViewRenderReq,
): boolean {
  if (!isRec(res) || nonCacheableRenders.has(res)) return false;
  if (res['paradigm'] === 'imp.frame@1' || res['tainted'] === true || res['frozen'] === true) return false;
  const doc = isRec(res['ui_document']) ? res['ui_document'] : null;
  if (doc) {
    if (isRec(doc['capabilities']) && doc['capabilities']['tainted'] === true) return false;
    if (doc['queries'] !== undefined) {
      if (!isRec(doc['queries'])) return false;
      for (const q of Object.values(doc['queries'])) {
        if (!isRec(q) || typeof q['kind'] !== 'string' || !CACHEABLE_SOURCES.has(q['kind'])) return false;
      }
    }
  }
  const iid = req?.instance_id || keySeg(key, 'i:');
  const inst = iid ? instances.find((r) => r.instance.id === iid)?.instance : undefined;
  if (inst?.detached_snapshot) return false;
  const cid = req?.class_id || inst?.class_id || keySeg(key, 'c:');
  const cr = cid ? classes.find((r) => r.class.id === cid || r.class.slug === cid) : undefined;
  const dr = cid ? details[cid]?.record : undefined;
  if (cr && dr) {
    if (dr.node_version > cr.node_version) return isClassRenderCacheable(dr.class);
    if (cr.node_version > dr.node_version) return isClassRenderCacheable(cr.class);
    return isClassRenderCacheable(cr.class) && isClassRenderCacheable(dr.class);
  }
  return isClassRenderCacheable(cr?.class ?? dr?.class);
}

export function filterCacheableRendered(
  rendered: Readonly<Record<string, ViewRenderResp>>,
  classes: readonly ViewClassRecord[],
  instances: readonly ViewInstanceRecord[],
  details: Readonly<Record<string, ViewClassGetResp>>,
): Record<string, ViewRenderResp> {
  const out: Record<string, ViewRenderResp> = {};
  for (const [k, v] of Object.entries(rendered)) {
    if (isRenderEntryCacheable(k, v, classes, instances, details)) out[k] = v;
  }
  return out;
}

export function resolveDirectTransport(opts?: ViewsDirectStoreOptions): DirectTransportShape | null {
  const tr = (opts?.transport ?? opts?.frameBridge?.transport) as DirectTransportShape | undefined;
  return tr && typeof tr.read === 'function' && typeof tr.commit === 'function' ? tr : null;
}

export function isDirectStoreMode(client: ViewsHttpClient, opts?: ViewsDirectStoreOptions): boolean {
  if (opts?.directStore !== undefined) return opts.directStore;
  const tr = resolveDirectTransport(opts);
  if (tr && tr.mode !== 'legacy' && ('pool' in tr || typeof tr.query === 'function')) return true;
  const base = (client.baseUrl ?? '').replace(/\/+$/, '');
  return /\/stores\/[^/?#]+$/.test(base);
}

const V1_PFX = '/api' + '/v1/';
const v1Path = (client: ViewsHttpClient, sid: string, seg: string): string => {
  const base = (client.baseUrl ?? '').replace(/\/+$/, '');
  const p = `${V1_PFX}${seg}`;
  return sid && sid !== 'default' && !/\/stores\/[^/?#]+$/.test(base) ? `/stores/${enc(sid)}${p}` : p;
};

const normV1Err = (err: unknown, mkErr: ViewsDirectErrorFactory): Error => {
  if (err instanceof Error && err.name === 'AbortError') return err;
  const r = isRec(err) ? err : {};
  const status = typeof r['status'] === 'number' ? r['status'] : 0;
  const rawCode = strOf(r['code']);
  const code = status === 401
    ? 'auth_required'
    : status === 409 && (!rawCode || rawCode === 'E_PRECONDITION_FAILED')
      ? 'E_CAS_CONFLICT'
      : rawCode || (status === 403 ? 'E_PERMISSION_DENIED' : 'E_STORE_HTTP');
  const msg = err instanceof Error && err.message ? err.message : (strOf(r['error']) || `Store HTTP ${status || 500}`);
  const out = mkErr(code, msg, status);
  if (status === 401) out.name = 'AuthRequiredError';
  return out;
};

const canonJson = (v: unknown): string => {
  if (v === null || typeof v !== 'object') return JSON.stringify(v) ?? 'null';
  if (Array.isArray(v)) return `[${v.map(canonJson).join(',')}]`;
  const ks = Object.keys(v as Record<string, unknown>).sort();
  return `{${ks.map((k) => `${JSON.stringify(k)}:${canonJson((v as Record<string, unknown>)[k])}`).join(',')}}`;
};

async function sha256Hex(val: unknown): Promise<string> {
  const txt = canonJson(val);
  const sub = globalThis.crypto?.subtle;
  if (sub && typeof TextEncoder === 'function') {
    const dig = await sub.digest('SHA-256', new TextEncoder().encode(txt));
    return [...new Uint8Array(dig)].map((b) => b.toString(16).padStart(2, '0')).join('');
  }
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < txt.length; i++) {
    const c = txt.charCodeAt(i);
    h1 = Math.imul(h1 ^ c, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ (c + i), 0x85ebca6b) >>> 0;
  }
  return `${h1.toString(16).padStart(8, '0')}${h2.toString(16).padStart(8, '0')}`.repeat(4);
}

const opStamps = new Map<string, number>();
const stampFor = (opId: string, fixed?: number): number => {
  if (fixed !== undefined) return fixed;
  const hit = opStamps.get(opId);
  if (hit !== undefined) return hit;
  const t = Date.now();
  if (opStamps.size > 256) opStamps.clear();
  opStamps.set(opId, t);
  return t;
};

const mkNode = (raw: unknown): NodeRecord | null => {
  if (!isRec(raw) || typeof raw['id'] !== 'string' || !isRec(raw['body'])) return null;
  if (raw['deleted'] === true) return null;
  return {
    id: raw['id'],
    tags: isArr(raw['tags']) ? raw['tags'].filter((t): t is string => typeof t === 'string') : [],
    owner: strOf(raw['owner']),
    body: raw['body'] as JsonObject,
    version: numOf(raw['version']),
    updated_at: numOf(raw['updated_at']),
  };
};

const putViewEdge = (src: string, dstId: string, kind: string): CommitOp =>
  ({ PutEdge: { src, dst: `node:${dstId}` as Handle, kind } }) as unknown as CommitOp;

const toClassRec = (n: NodeRecord): ViewClassRecord => ({
  node_version: n.version,
  owner: n.owner,
  updated_at_ms: numOf(n.body['updated_at_ms'], n.updated_at),
  class: n.body as unknown as ViewClassBody,
});

const toInstRec = (n: NodeRecord, follows?: string): ViewInstanceRecord => ({
  node_version: n.version,
  owner: n.owner,
  updated_at_ms: numOf(n.body['updated_at_ms'], n.updated_at),
  instance: n.body as unknown as ViewInstanceBody,
  ...(follows ? { follows_selection_of: follows } : {}),
});

const cleanTagSlug = (s: string): string => s.trim().toLowerCase().replace(/[^a-z0-9._-]+/g, '-').replace(/^-|-$/g, '') || 'default';

const clampDocReadOnly = (doc: UiDocument): UiDocument => {
  const cmds = (doc.commands ?? []).filter((c) => c.door === 'read' && !('call' in c.op) && c.capabilities.every(isReadOnlyCapability));
  const keep = new Set(cmds.map((c) => c.id));
  const strip = (node: UiNode): UiNode => {
    const { on: rawOn, children, each, ...rest } = node;
    const on = rawOn
      ? Object.fromEntries(Object.entries(rawOn).filter(([, b]) => 'command' in b && keep.has(b.command)))
      : undefined;
    return {
      ...rest,
      ...(on && Object.keys(on).length ? { on } : {}),
      ...(children ? { children: children.map(strip) } : {}),
      ...(each ? { each: { ...each, template: strip(each.template) } } : {}),
    };
  };
  return {
    ...doc,
    commands: cmds,
    root: typeof doc.root === 'string' ? doc.root : strip(doc.root),
    ...(doc.nodes ? { nodes: doc.nodes.map(strip) } : {}),
    ...(doc.capabilities ? { capabilities: clampTaintedManifest({ ...doc.capabilities, tainted: true }) } : {}),
  };
};

function compileViewSpecClient(
  spec: JsonObject,
  clsId: string,
  cls: ViewClassBody | undefined,
  mode: MountMode,
  tainted: boolean,
  frozen: boolean,
  preFetchedForm: Record<string, JsonValue>,
): UiDocument {
  const rawParams = isRec(spec['params']) ? spec['params'] : {};
  const params: Record<string, { readonly default: string; readonly url?: boolean }> = {};
  for (const [k, v] of Object.entries(rawParams)) {
    if (!isRec(v)) continue;
    const dv = v['default'];
    const defStr = typeof dv === 'string' ? dv : (typeof dv === 'number' || typeof dv === 'boolean' ? String(dv) : '');
    params[k] = { default: defStr, ...(typeof v['url'] === 'boolean' && { url: v['url'] }) };
  }
  const rawSources = isRec(spec['sources']) ? spec['sources'] : {};
  const queries: Record<string, QuerySpec> = {};
  const form: Record<string, { readonly default: JsonValue }> = {};
  for (const [k, v] of Object.entries(preFetchedForm)) form[k] = { default: v };
  const reads: string[] = [];
  const caps = new Set<Capability>(['ui.read']);
  for (const [name, src] of Object.entries(rawSources)) {
    if (!isRec(src) || !isRec(src['read'])) continue;
    const rd = src['read'];
    if (isRec(rd['Nodes'])) {
      const nd = rd['Nodes'];
      const tags = isArr(nd['tags']) ? nd['tags'].filter((x): x is string => typeof x === 'string') : [];
      const anyTags = isArr(nd['any_tags']) ? nd['any_tags'].filter((x): x is string => typeof x === 'string') : [];
      const excludeTags = isArr(nd['exclude_tags']) ? nd['exclude_tags'].filter((x): x is string => typeof x === 'string') : [];
      for (const t of [...tags, ...anyTags]) { reads.push(t); caps.add(`state.read:${t}`); }
      queries[name] = {
        kind: 'nodes',
        ...(typeof nd['owner'] === 'string' && { owner: nd['owner'] }),
        ...(tags.length && { tags }),
        ...(anyTags.length && { anyTags }),
        ...(excludeTags.length && { excludeTags }),
        ...(typeof nd['limit'] === 'number' && { limit: nd['limit'] }),
      };
    } else if (isRec(rd['TableQuery']) && typeof rd['TableQuery']['table'] === 'string') {
      const tq = rd['TableQuery'], tbl = tq['table'] as string;
      reads.push(tbl); caps.add(`state.read:${tbl}`);
      const qObj = isRec(tq['query']) ? tq['query'] : {};
      queries[name] = { kind: 'table', table: tbl, ...(typeof qObj['limit'] === 'number' && { limit: qObj['limit'] }) };
    }
  }
  const cmds: DeclarativeCommand[] = [];
  const rawActs = isRec(spec['actions']) ? spec['actions'] : {};
  if (!tainted && !frozen) {
    for (const [aid, act] of Object.entries(rawActs)) {
      if (!isRec(act) || typeof act['target'] !== 'string') continue;
      const door = act['door'] === 'read' || act['door'] === 'one-way' ? act['door'] : 'two-way';
      const cap = (strOf(act['capability']) || 'ui.read') as Capability;
      cmds.push({
        id: aid,
        title: strOf(act['label']) || aid,
        description: strOf(act['label']) || aid,
        door,
        capabilities: [cap],
        op: { call: { method: act['target'], args: (isRec(act['args']) ? act['args'] : {}) as Record<string, JsonValue> } },
      });
    }
  }
  const lowerAtom = (a: unknown, idx: number): UiNode => {
    const o = isRec(a) ? a : {};
    const id = strOf(o['id']) || `n-${idx}`;
    const kind = strOf(o['kind']) || 'text';
    const textVal = strOf(o['template']) || strOf(o['text']) || strOf(o['title']) || '';
    if (kind === 'markdown') {
      return { id, tag: 'imp-markdown', props: { markdown: strOf(o['content']) || textVal } };
    }
    if (kind === 'badge') return { id, tag: 'imp-badge', props: { text: textVal } };
    if (kind === 'kpi') {
      return { id, tag: 'imp-kpi', props: { label: strOf(o['title']) || id, value: textVal || '—' } };
    }
    if (kind === 'button') {
      const actId = strOf(o['action']);
      return {
        id,
        tag: 'imp-button',
        props: { label: strOf(o['label']) || strOf(o['title']) || 'Run' },
        ...(actId && cmds.some((c) => c.id === actId) && { on: { 'imp-click': { command: actId } } }),
      };
    }
    if (kind === 'list' || kind === 'table') {
      const srcName = strOf(o['source']), formKey = `src_${srcName}`;
      const tag = kind === 'table' ? 'imp-table' : 'imp-list';
      const srcRef = formKey in form ? { $ref: `form.${formKey}` as const } : srcName in queries ? { $ref: `query.${srcName}` as const } : undefined;
      return { id, tag, props: { ...(srcRef ? { items: srcRef } : { emptyLabel: strOf(o['empty_label']) || 'No items' }) } };
    }
    if (kind === 'section' || kind === 'card' || kind === 'stack') {
      const kids = isArr(o['atoms']) ? o['atoms'].map((c, j) => lowerAtom(c, idx * 100 + j + 1)) : [];
      return { id, tag: kind === 'section' ? 'imp-section' : 'imp-stack', ...(kids.length && { children: kids }) };
    }
    return { id, tag: 'imp-markdown', props: { markdown: textVal } };
  };
  const rawAtoms = isArr(spec['atoms']) ? spec['atoms'] : [];
  const layout = strOf(spec['layout']);
  const rootTag: `imp-${string}` = layout === 'grid' && mode !== 'inline' ? 'imp-grid' : 'imp-stack';
  const root: UiNode = { id: 'root', tag: rootTag, children: rawAtoms.map((a, i) => lowerAtom(a, i + 1)) };
  const doc: UiDocument = {
    schemaVersion: 1,
    id: strOf(spec['id']) || clsId || 'view',
    ...(typeof spec['title'] === 'string' ? { title: spec['title'] } : cls ? { title: cls.title } : {}),
    capabilities: { capabilities: [...caps], ...(reads.length && { reads }) },
    ...(Object.keys(queries).length && { queries }),
    ...(Object.keys(form).length && { form }),
    ...(Object.keys(params).length && { params }),
    ...(cmds.length && { commands: cmds }),
    root,
  };
  return tainted || frozen ? clampDocReadOnly(doc) : doc;
}

export interface DirectViewsOpContext {
  readonly client: ViewsHttpClient;
  readonly storeId: string;
  readonly signal: AbortSignal;
  readonly clientOpId: string;
  readonly createdAt?: number;
  readonly host?: ViewsDirectStoreOptions | undefined;
  readonly getViewer?: () => string;
  readonly mkErr: ViewsDirectErrorFactory;
}

export async function probeDirectOp(
  client: ViewsHttpClient,
  sid: string,
  opId: string,
  sig: AbortSignal,
  host?: ViewsDirectStoreOptions,
): Promise<OpProbeResult | null> {
  const tr = resolveDirectTransport(host);
  if (tr?.probeOp) {
    return tr.probeOp(sid, opId, sig).catch(() => null);
  }
  try {
    const r = await client.fetch(v1Path(client, sid, `ops/${enc(opId)}`), { signal: sig });
    if (r.status === 404) return { status: 'not_found', committed: false };
    const raw = await r.json().catch(() => null);
    if (r.status === 409 && isRec(raw) && raw['code'] === 'E_OP_UNKNOWN') {
      return { status: 'unknown', committed: false, code: 'E_OP_UNKNOWN', ...(typeof raw['error'] === 'string' && { error: raw['error'] }) };
    }
    if (!r.ok || !isRec(raw)) return null;
    const rec = isRec(raw['record']) ? raw['record'] : raw;
    const st = rec['status'] === 'pending' || rec['status'] === 'committed' || rec['status'] === 'rejected' ? rec['status'] : 'unknown';
    return {
      status: st,
      committed: st === 'committed',
      ...(typeof rec['seq'] === 'number' && { headSeq: rec['seq'] }),
      ...(typeof rec['head_seq'] === 'number' && { headSeq: rec['head_seq'] }),
      ...(typeof rec['boot_id'] === 'string' && { bootId: rec['boot_id'] }),
      ...(typeof rec['code'] === 'string' && { code: rec['code'] }),
      ...(typeof rec['error'] === 'string' && { error: rec['error'] }),
      ...(rec['outcome'] !== undefined && { outcome: rec['outcome'] as JsonValue }),
    };
  } catch {
    return null;
  }
}

export function extractDirectCreatedInstId(raw: unknown): string {
  if (!isRec(raw)) return '';
  if (isArr(raw['nodes'])) {
    for (const n of raw['nodes']) {
      if (isRec(n) && typeof n['id'] === 'string' && n['id'].startsWith('vi_')) return n['id'];
    }
  }
  const i = isRec(raw['instance'])
    ? raw['instance']
    : isRec(raw['record']) && isRec(raw['record']['instance'])
      ? raw['record']['instance']
      : null;
  return typeof i?.['id'] === 'string' ? i['id'] : (typeof raw['instance_id'] === 'string' ? raw['instance_id'] : '');
}

async function v1ReadRaw(
  client: ViewsHttpClient,
  sid: string,
  read: unknown,
  sig: AbortSignal,
  host?: ViewsDirectStoreOptions,
  mkErr: ViewsDirectErrorFactory = (code, msg, status) => Object.assign(new Error(msg), { code, status }),
): Promise<Record<string, unknown>> {
  const tr = resolveDirectTransport(host);
  const dsClient = tr?.client?.(sid);
  if (dsClient) {
    try {
      const res = await dsClient.read({ op: 'read', read }, { signal: sig });
      return isRec(res.data?.result) ? res.data.result : {};
    } catch (e) {
      throw normV1Err(e, mkErr);
    }
  }
  if (tr && isRec(read)) {
    try {
      if (isRec(read['Node']) && typeof read['Node']['id'] === 'string') {
        const res = await tr.read(sid, { kind: 'node', id: read['Node']['id'] }, sig);
        return { Node: res.kind === 'node' ? res.node : null };
      }
      if (isRec(read['Nodes'])) {
        const nd = read['Nodes'];
        const res = await tr.read(sid, {
          kind: 'nodes',
          ...(isArr(nd['tags']) && { tags: nd['tags'].filter((t): t is string => typeof t === 'string') }),
          ...(isArr(nd['any_tags']) && { anyTags: nd['any_tags'].filter((t): t is string => typeof t === 'string') }),
          ...(isArr(nd['exclude_tags']) && { excludeTags: nd['exclude_tags'].filter((t): t is string => typeof t === 'string') }),
          ...(typeof nd['limit'] === 'number' && { limit: nd['limit'] }),
        }, sig);
        return { Nodes: res.kind === 'nodes' ? res.items : [] };
      }
      if (isRec(read['Edges'])) {
        const ed = read['Edges'];
        const src = typeof ed['src'] === 'string' ? ed['src'] : '';
        const dst = typeof ed['dst'] === 'string' ? ed['dst'] : '';
        const res = await tr.read(sid, {
          kind: 'edges',
          nodeId: src || dst,
          dir: src ? 'out' : 'in',
          ...(typeof ed['kind'] === 'string' && { edgeKind: ed['kind'] }),
        }, sig);
        return { Edges: res.kind === 'edges' ? res.edges : [] };
      }
    } catch (e) {
      throw normV1Err(e, mkErr);
    }
  }
  try {
    const env = await client.json<{ readonly result?: unknown }>(v1Path(client, sid, 'read'), {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ op: 'read', read }),
      signal: sig,
    });
    return isRec(env?.result) ? env.result : {};
  } catch (e) {
    throw normV1Err(e, mkErr);
  }
}

async function v1QueryTaggedRaw(
  client: ViewsHttpClient,
  sid: string,
  query: Record<string, unknown>,
  sig: AbortSignal,
  host?: ViewsDirectStoreOptions,
  mkErr: ViewsDirectErrorFactory = (code, msg, status) => Object.assign(new Error(msg), { code, status }),
): Promise<{ readonly items: readonly { readonly node: NodeRecord; readonly out_edges: readonly Record<string, unknown>[] }[]; readonly exhausted: boolean }> {
  const tr = resolveDirectTransport(host);
  const dsClient = tr?.client?.(sid);
  const parseItems = (env: unknown) => {
    const r = isRec(env) && isRec(env['result']) ? env['result'] : null;
    const items = r && isArr(r['items']) ? r['items'] : [];
    const out: { readonly node: NodeRecord; readonly out_edges: readonly Record<string, unknown>[] }[] = [];
    for (const it of items) {
      if (!isRec(it)) continue;
      const n = mkNode(it['node']);
      if (!n) continue;
      const oe = isArr(it['out_edges']) ? it['out_edges'].filter(isRec) : [];
      out.push({ node: n, out_edges: oe });
    }
    return { items: out, exhausted: r?.['exhausted'] !== false };
  };
  if (dsClient) {
    try {
      const res = await dsClient.query({ op: 'tagged_page', query }, { signal: sig });
      return parseItems(res.data);
    } catch (e) {
      throw normV1Err(e, mkErr);
    }
  }
  if (tr?.query) {
    try {
      const res = await tr.query(sid, { op: 'tagged_page', query }, sig);
      return parseItems(res.data);
    } catch (e) {
      throw normV1Err(e, mkErr);
    }
  }
  if (tr && !tr.query) {
    const lim = numOf(query['limit'], 200);
    const ndRes = await v1ReadRaw(client, sid, { Nodes: { tags: [strOf(query['tag'])], limit: lim } }, sig, host, mkErr);
    const list = isArr(ndRes['Nodes']) ? ndRes['Nodes'] : [];
    return { items: list.flatMap((x) => { const n = mkNode(x); return n ? [{ node: n, out_edges: [] }] : []; }), exhausted: list.length < lim };
  }
  try {
    const env = await client.json<unknown>(v1Path(client, sid, 'query'), {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ op: 'tagged_page', query }),
      signal: sig,
    });
    return parseItems(env);
  } catch (e) {
    throw normV1Err(e, mkErr);
  }
}

async function v1CommitRaw(
  client: ViewsHttpClient,
  sid: string,
  opId: string,
  preconditions: readonly Precondition[],
  ops: readonly CommitOp[],
  sig: AbortSignal,
  host?: ViewsDirectStoreOptions,
  mkErr: ViewsDirectErrorFactory = (code, msg, status) => Object.assign(new Error(msg), { code, status }),
): Promise<Record<string, unknown>> {
  const tr = resolveDirectTransport(host);
  const dsClient = tr?.client?.(sid);
  if (dsClient) {
    try {
      const res = await dsClient.commit({ client_op_id: opId, preconditions, ops }, { signal: sig });
      return isRec(res.data) ? res.data : {};
    } catch (e) {
      throw normV1Err(e, mkErr);
    }
  }
  if (tr) {
    const r = await tr.commit({ storeId: sid, clientOpId: opId, preconditions, ops }, sig);
    if (!r.ok) {
      const st = r.kind === 'auth_required' ? 401 : r.kind === 'permission' || r.kind === 'vetoed' ? 403 : r.kind === 'precondition' || r.kind === 'idempotency' ? 409 : r.kind === 'validation' ? 400 : 500;
      const err = mkErr(r.code ?? (st === 409 ? 'E_CAS_CONFLICT' : 'E_COMMIT_FAILED'), r.message, st);
      if (st === 401) err.name = 'AuthRequiredError';
      throw err;
    }
    return { head_seq: r.headSeq, client_op_id: opId, deduped: Boolean(r.deduplicated) };
  }
  try {
    const res = await client.json<Record<string, unknown>>(v1Path(client, sid, 'commit'), {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'Idempotency-Key': opId },
      body: JSON.stringify({ client_op_id: opId, preconditions, ops }),
      signal: sig,
    });
    return isRec(res) ? res : {};
  } catch (e) {
    throw normV1Err(e, mkErr);
  }
}

const instTags = (inst: ViewInstanceBody): string[] => [
  'view_instance',
  `view:class:${inst.class_id}`,
  `view:surface:${inst.surface}`,
  `view:workbench:${inst.placement.workbench_id}`,
  `status:${inst.lifecycle}`,
];

function buildMergedInstance(
  op: ViewsOpKind,
  cur: ViewInstanceBody | null,
  body: Record<string, JsonValue>,
  viewer: string,
  tid: string,
): { readonly next: ViewInstanceBody; readonly follows?: string } {
  const base: ViewInstanceBody = cur ?? {
    id: tid,
    class_id: strOf(body['class_id']),
    upgrade_policy: body['upgrade_policy'] === 'pin_version' ? 'pin_version' : 'follow_latest',
    ...(typeof body['pinned_class_version'] === 'number' && { pinned_class_version: body['pinned_class_version'] }),
    surface: (strOf(body['surface']) as ViewSurface) || 'grid',
    placement: {
      workbench_id: strOf(body['workbench_id']) || 'default',
      ...(typeof body['workbench_scope'] === 'string' && { workbench_scope: body['workbench_scope'] as WorkbenchScope }),
      ...(typeof body['container_id'] === 'string' && { container_id: body['container_id'] }),
      ...(typeof body['page_slug'] === 'string' && { page_slug: body['page_slug'] }),
      ...(typeof body['page_nav'] === 'string' && { page_nav: body['page_nav'] as PageNavMode }),
      order: numOf(body['order']),
      ...(isRec(body['grid']) && { grid: body['grid'] as unknown as GridPlacement }),
      size_slot: (strOf(body['size_slot']) as SizeSlot) || 'md',
      pinned: body['pinned'] === true,
      ...(isRec(body['tier_deltas']) && { tier_deltas: body['tier_deltas'] as unknown as ViewPerTierLayoutDeltas }),
    },
    param_values: (isRec(body['param_values']) ? body['param_values'] : {}) as JsonObject,
    filter_state: (isRec(body['filter_state']) ? body['filter_state'] : {}) as JsonObject,
    ...(isArr(body['link_bindings']) && { link_bindings: body['link_bindings'] as unknown as readonly ParamLinkBinding[] }),
    ...(typeof body['title_override'] === 'string' && { title_override: body['title_override'] }),
    lifecycle: 'active',
  };
  if (op === 'inst.create') {
    return { next: base, ...(typeof body['follows_selection_of'] === 'string' && { follows: body['follows_selection_of'] }) };
  }
  if (op === 'inst.move') {
    const { container_id: curCid, grid: curGrid, tier_deltas: curTd, split_ratio: curSplit, ...restPl } = base.placement;
    const td = curTd || isRec(body['tier_deltas'])
      ? { ...curTd, ...(isRec(body['tier_deltas']) ? (body['tier_deltas'] as Record<string, ViewLayoutDelta>) : {}) }
      : undefined;
    if (td && typeof body['clear_tier'] === 'string') delete td[body['clear_tier'] as ViewportTier];
    const nextCid = body['clear_container_id'] === true ? undefined : typeof body['container_id'] === 'string' ? body['container_id'] : curCid;
    const nextGrid = body['clear_grid'] === true ? undefined : isRec(body['grid']) ? (body['grid'] as unknown as GridPlacement) : curGrid;
    const nextSplit = typeof body['split_ratio'] === 'number' ? body['split_ratio'] : curSplit;
    const pl: ViewPlacement = {
      ...restPl,
      ...(typeof body['workbench_id'] === 'string' && { workbench_id: body['workbench_id'] }),
      ...(typeof body['workbench_scope'] === 'string' && { workbench_scope: body['workbench_scope'] as WorkbenchScope }),
      ...(nextCid !== undefined && { container_id: nextCid }),
      ...(typeof body['page_slug'] === 'string' && { page_slug: body['page_slug'] }),
      ...(typeof body['page_nav'] === 'string' && { page_nav: body['page_nav'] as PageNavMode }),
      order: typeof body['order'] === 'number' ? body['order'] : base.placement.order,
      ...(nextGrid !== undefined && { grid: nextGrid }),
      ...(nextSplit !== undefined && { split_ratio: nextSplit }),
      size_slot: typeof body['size_slot'] === 'string' ? (body['size_slot'] as SizeSlot) : base.placement.size_slot,
      pinned: typeof body['pinned'] === 'boolean' ? body['pinned'] : base.placement.pinned,
      ...(td && Object.keys(td).length ? { tier_deltas: td as ViewPerTierLayoutDeltas } : {}),
    };
    return { next: { ...base, ...(typeof body['surface'] === 'string' && { surface: body['surface'] as ViewSurface }), placement: pl } };
  }
  if (op === 'inst.select') {
    const sel = { ...base.selection };
    if (body['clear'] === true) delete sel[viewer];
    else if (isArr(body['selection'])) sel[viewer] = body['selection'] as unknown as readonly FrameSelectionRef[];
    return { next: { ...base, selection: sel } };
  }
  if (op === 'inst.delete') {
    const lc: ViewInstanceLifecycle = body['restore'] ? 'active' : body['force_close'] ? 'closed' : 'soft_closed';
    return { next: { ...base, lifecycle: lc } };
  }
  const { title_override: curTitle, ...restBase } = base;
  const nextTitle = body['clear_title_override'] === true ? undefined : typeof body['title_override'] === 'string' ? body['title_override'] : curTitle;
  const next: ViewInstanceBody = {
    ...restBase,
    ...(typeof body['rebind_class_id'] === 'string' && { class_id: body['rebind_class_id'] }),
    ...(nextTitle !== undefined && { title_override: nextTitle }),
    ...(typeof body['upgrade_policy'] === 'string' && { upgrade_policy: body['upgrade_policy'] as UpgradePolicy }),
    ...(typeof body['pinned_class_version'] === 'number' && { pinned_class_version: body['pinned_class_version'] }),
    ...(isRec(body['param_values']) && { param_values: body['param_values'] as JsonObject }),
    ...(isRec(body['filter_state']) && { filter_state: body['filter_state'] as JsonObject }),
    ...(isArr(body['link_bindings']) && { link_bindings: body['link_bindings'] as unknown as readonly ParamLinkBinding[] }),
  };
  return {
    next,
    ...(body['clear_follows_selection'] !== true && typeof body['follows_selection_of'] === 'string' && { follows: body['follows_selection_of'] }),
  };
}

export async function execDirectViewsOp(
  ctx: DirectViewsOpContext,
  op: ViewsOpKind,
  tid: string,
  body: Record<string, JsonValue>,
): Promise<{ readonly result: TransportCommitResult; readonly payload: Record<string, unknown> }> {
  const { client, storeId: sid, signal: sig, clientOpId: opId, host, mkErr } = ctx;
  const viewer = ctx.getViewer?.() || host?.getViewerUserName?.() || 'human:owner';
  const now = stampFor(opId, ctx.createdAt);
  try {
    let preconditions: Precondition[] = [];
    let ops: CommitOp[] = [];
    let payload: Record<string, unknown> = {};
    let resFollows: string | undefined;
    if (op.startsWith('inst.')) {
      const id = op === 'inst.create' ? (tid.startsWith('vi_pending_') ? `vi_${opId.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 48)}` : tid) : tid;
      const curRaw = op === 'inst.create' ? null : (await v1ReadRaw(client, sid, { Node: { id } }, sig, host, mkErr))['Node'];
      const curNode = mkNode(curRaw);
      const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : (curNode?.version ?? (op === 'inst.create' ? 0 : 1));
      const curBody = curNode ? (curNode.body as unknown as ViewInstanceBody) : null;
      const { next, follows } = buildMergedInstance(op, curBody, body, viewer, id);
      resFollows = follows;
      let delFollows: CommitOp[] = [];
      if (op === 'inst.update' && (follows || body['clear_follows_selection'] === true)) {
        const er = await v1ReadRaw(client, sid, { Edges: { src: id, kind: 'follows_selection' } }, sig, host, mkErr).catch((): Record<string, unknown> => ({}));
        const curEdges = isArr(er['Edges']) ? er['Edges'] : [];
        delFollows = curEdges.flatMap((e) =>
          isRec(e) && typeof e['dst'] === 'string'
            ? [{ DeleteEdge: { src: id, dst: e['dst'] as Handle, kind: 'follows_selection' } }]
            : [],
        );
      }
      preconditions = [{ NodeVersion: { id, expected: op === 'inst.create' ? 0 : exp } }];
      ops = [
        { PutNode: { id, tags: instTags(next), body: next as unknown as JsonObject } },
        ...delFollows,
        ...(op === 'inst.create'
          ? [
              putViewEdge(id, next.placement.workbench_id, 'placed_in'),
              putViewEdge(id, next.class_id, 'instance_of'),
              ...(follows ? [putViewEdge(id, follows, 'follows_selection')] : []),
            ]
          : op === 'inst.update' && follows
            ? [putViewEdge(id, follows, 'follows_selection')]
            : []),
        { EmitEvent: { kind: op === 'inst.create' ? 'view.instance.created' : op === 'inst.move' ? 'view.instance.moved' : op === 'inst.delete' ? 'view.instance.deleted' : 'view.instance.updated', target: id, payload: { instance_id: id, class_id: next.class_id, surface: next.surface, lifecycle: next.lifecycle } } },
      ];
      const rec: ViewInstanceRecord = { node_version: (curNode?.version ?? 0) + 1, owner: curNode?.owner || viewer, updated_at_ms: now, instance: next, ...(follows && { follows_selection_of: follows }) };
      payload = { record: rec };
    } else {
      const [g, act] = op.split('.') as ['ann' | 'sf' | 'rec', 'save' | 'delete'];
      const kind = g === 'ann' ? 'view_annotation' : g === 'sf' ? 'view_saved_filter' : 'view_record';
      const cid = strOf(body['class_id']);
      if (act === 'delete') {
        const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
        if (exp !== undefined) preconditions = [{ NodeVersion: { id: tid, expected: exp } }];
        ops = [{ DeleteNode: { id: tid } }];
        payload = { deleted: true, id: tid };
      } else {
        const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
        const wk = g === 'ann' ? 'annotation' : g === 'sf' ? 'saved_filter' : 'record';
        const itemBody: JsonObject = { ...body, id: tid, class_id: cid, lifecycle: 'active', created_at_ms: now, updated_at_ms: now };
        if (exp !== undefined) preconditions = [{ NodeVersion: { id: tid, expected: exp } }];
        ops = [
          { PutNode: { id: tid, tags: [kind, `view:class:${cid}`, ...(g === 'rec' && typeof body['collection'] === 'string' ? [`view:collection:${body['collection']}`] : []), 'status:active'], body: itemBody } },
          putViewEdge(tid, cid, 'owned_by_class'),
          ...(g === 'ann' && typeof body['target_id'] === 'string' ? [putViewEdge(tid, body['target_id'], 'annotates')] : []),
        ];
        payload = { item: { node_version: (exp ?? 0) + 1, owner: viewer, [wk]: itemBody } };
      }
    }
    const tr = resolveDirectTransport(host);
    if (tr && !tr.client) {
      const res = await tr.commit({ storeId: sid, clientOpId: opId, preconditions, ops }, sig);
      return { result: res, payload: { ...payload, seq: res.ok ? res.headSeq : 0, ...(res.ok && res.deduplicated !== undefined && { deduped: res.deduplicated }) } };
    }
    const res = await v1CommitRaw(client, sid, opId, preconditions, ops, sig, host, mkErr);
    const nodes = isArr(res['nodes']) ? res['nodes'] : [];
    const node0 = mkNode(nodes[0]);
    if (node0 && op.startsWith('inst.') && isRec(payload['record'])) {
      payload = { record: toInstRec(node0, resFollows) };
    }
    const headSeq = numOf(res['head_seq'], numOf(res['seq']));
    return {
      result: { ok: true, headSeq, clientOpId: opId, ...(typeof res['deduped'] === 'boolean' && { deduped: res['deduped'], deduplicated: res['deduped'] }) },
      payload: { ...payload, seq: headSeq, ...(typeof res['deduped'] === 'boolean' && { deduped: res['deduped'] }) },
    };
  } catch (err) {
    const r = isRec(err) ? err : {};
    const status = typeof r['status'] === 'number' ? r['status'] : 0;
    const msg = err instanceof Error ? err.message : String(err);
    const code = strOf(r['code']);
    if (status === 409) {
      if (code === 'E_OP_UNKNOWN') return { result: { ok: false, kind: 'unknown', code, message: msg, sent: true }, payload: {} };
      if (code === 'E_IDEMPOTENCY_MISMATCH') return { result: { ok: false, kind: 'idempotency', code, message: msg, sent: true }, payload: {} };
      const sv = typeof r['server_version'] === 'number' ? r['server_version'] : Number(/\bgot (\d+)/.exec(msg)?.[1] ?? 0);
      return { result: { ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message: msg, sent: true, serverVersion: Number.isFinite(sv) ? sv : 0 }, payload: {} };
    }
    const kind = status === 401 ? 'auth_required' : status === 403 ? 'permission' : status === 400 || status === 404 || status === 422 ? 'validation' : 'network';
    return { result: { ok: false, kind, ...(code && { code }), message: msg, sent: true }, payload: {} };
  }
}

export function createDirectViewsBackend(opts: {
  readonly client: ViewsHttpClient;
  readonly getStoreId: () => string;
  readonly isOffline: () => boolean;
  readonly host?: ViewsDirectStoreOptions | undefined;
  readonly mkErr: ViewsDirectErrorFactory;
  readonly normalizeChannel: (ch?: string) => string;
  readonly parseSourceView: (sv?: string) => string | undefined;
  readonly mintOpId: () => string;
}) {
  const { client, getStoreId, isOffline, host, mkErr } = opts;
  const sid = () => getStoreId();
  const sigRead = (read: unknown, sig: AbortSignal) => v1ReadRaw(client, sid(), read, sig, host, mkErr);
  const sigQuery = (q: Record<string, unknown>, sig: AbortSignal) => v1QueryTaggedRaw(client, sid(), q, sig, host, mkErr);
  const sigCommit = (opId: string, pre: readonly Precondition[], ops: readonly CommitOp[], sig: AbortSignal) =>
    v1CommitRaw(client, sid(), opId, pre, ops, sig, host, mkErr);
  const g1 = <T>(act: string, block: boolean, fn: () => Promise<T>): Promise<T> =>
    block ? Promise.reject(mkErr('E_OFFLINE_ONE_WAY', `E_OFFLINE_ONE_WAY: '${act}' is blocked while offline.`)) : fn();
  const resolveClassNode = async (idOrSlug: string, sig: AbortSignal): Promise<NodeRecord | null> => {
    const direct = mkNode((await sigRead({ Node: { id: idOrSlug } }, sig))['Node']);
    if (direct && direct.tags.includes('view_class')) return direct;
    const alt = !idOrSlug.startsWith('vc_') ? mkNode((await sigRead({ Node: { id: `vc_${idOrSlug}` } }, sig))['Node']) : null;
    if (alt && alt.tags.includes('view_class')) return alt;
    const list = await sigRead({ Nodes: { tags: ['view_class', `view:slug:${idOrSlug}`], limit: 1 } }, sig);
    return isArr(list['Nodes']) ? mkNode(list['Nodes'][0]) : null;
  };
  const loadRevisions = async (classId: string, sig: AbortSignal): Promise<ViewRevisionBody[]> => {
    const res = await sigRead({ Nodes: { tags: ['view_revision', `view:class:${classId}`], limit: 50 } }, sig);
    const out: ViewRevisionBody[] = [];
    for (const raw of isArr(res['Nodes']) ? res['Nodes'] : []) {
      const n = mkNode(raw);
      if (n) out.push(n.body as unknown as ViewRevisionBody);
    }
    return out.sort((a, b) => b.version - a.version);
  };
  const listClasses = async (o: { readonly includeTrashed?: boolean; readonly limit?: number }, sig: AbortSignal): Promise<ViewClassListResp> => {
    const lim = Math.min(500, Math.max(1, o.limit ?? 200));
    const { items, exhausted } = await sigQuery({ tag: 'view_class', limit: lim }, sig);
    const classes: ViewClassRecord[] = [];
    for (const it of items) {
      const rec = toClassRec(it.node);
      if (rec.class.lifecycle === 'deleted') continue;
      if (!o.includeTrashed && rec.class.lifecycle === 'trashed') continue;
      classes.push(rec);
    }
    classes.sort((a, b) => a.class.slug.localeCompare(b.class.slug) || a.class.id.localeCompare(b.class.id));
    return { classes: classes.slice(0, lim), truncated: !exhausted || classes.length > lim };
  };
  const getClass = async (classId: string, o: { readonly version?: number; readonly includeRevisions?: boolean }, sig: AbortSignal): Promise<ViewClassGetResp> => {
    const node = await resolveClassNode(classId, sig);
    if (!node) throw mkErr('E_NOT_FOUND', `view_class '${classId}' not found`, 404);
    const rec = toClassRec(node);
    const revs = o.includeRevisions || o.version !== undefined ? await loadRevisions(rec.class.id, sig) : [];
    const targetVer = o.version ?? rec.class.lkg_version;
    const revHit = revs.find((r) => r.version === targetVer);
    return {
      record: rec,
      active_spec: revHit ? revHit.spec : rec.class.spec,
      active_spec_sha256: revHit ? revHit.spec_sha256 : rec.class.spec_sha256,
      active_version: revHit ? revHit.version : targetVer,
      mirror_state: 'disabled',
      ...(o.includeRevisions && { revisions: revs }),
    };
  };
  const listInstances = async (o: { readonly includeClosed?: boolean; readonly limit?: number }, sig: AbortSignal): Promise<ViewInstanceListResp> => {
    const lim = Math.min(500, Math.max(1, o.limit ?? 200));
    const { items, exhausted } = await sigQuery({ tag: 'view_instance', include_out_edges: true, limit: lim }, sig);
    const out: ViewInstanceRecord[] = [];
    for (const it of items) {
      const followEdge = it.out_edges.find((e) => e['kind'] === 'follows_selection' && typeof e['dst'] === 'string');
      const follow = followEdge ? strOf(followEdge['dst']).replace(/^node:/, '') : undefined;
      const rec = toInstRec(it.node, follow);
      if (!o.includeClosed && (rec.instance.lifecycle === 'closed' || rec.instance.lifecycle === 'soft_closed')) continue;
      out.push(rec);
    }
    out.sort((a, b) => a.instance.placement.order - b.instance.placement.order || a.instance.id.localeCompare(b.instance.id));
    return { instances: out.slice(0, lim), truncated: !exhausted || out.length > lim };
  };
  const runSimpleOp = async (op: ViewsOpKind, tid: string, body: Record<string, JsonValue>, sig: AbortSignal, opId = opts.mintOpId()) => {
    const r = await execDirectViewsOp({ client, storeId: sid(), signal: sig, clientOpId: opId, host, mkErr }, op, tid, body);
    if (!r.result.ok) {
      const st = r.result.kind === 'auth_required' ? 401 : r.result.kind === 'permission' ? 403 : r.result.kind === 'precondition' || r.result.kind === 'idempotency' ? 409 : 400;
      const err = mkErr(r.result.code ?? (st === 409 ? 'E_CAS_CONFLICT' : 'E_VIEW_OP_FAILED'), r.result.message, st);
      if (st === 401) err.name = 'AuthRequiredError';
      throw err;
    }
    return r.payload;
  };
  const listOv = async (tag: string, classId: string, sig: AbortSignal, lim = 100): Promise<NodeRecord[]> => {
    const res = await sigRead({ Nodes: { tags: [tag, `view:class:${classId}`], limit: lim } }, sig);
    return (isArr(res['Nodes']) ? res['Nodes'] : []).flatMap((x) => { const n = mkNode(x); return n ? [n] : []; });
  };
  return {
    listClasses,
    getClass,
    async saveClass(req: ViewClassSaveReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewClassSaveResp> {
      return g1('view_class_save', Boolean(req.approve_widening) && isOffline(), async () => {
        const slug = cleanTagSlug(req.slug), id = `vc_${slug}`, cur = await resolveClassNode(id, sig);
        const curCls = cur ? toClassRec(cur).class : null;
        const ver = (curCls?.class_version ?? 0) + 1;
        const sha = await sha256Hex(req.spec);
        const now = stampFor(opId);
        const viewer = host?.getViewerUserName?.() || 'human:owner';
        const caps = req.capabilities ?? curCls?.capabilities ?? { capabilities: ['ui.read'] };
        const granted = curCls?.granted_manifest ?? curCls?.capabilities;
        const widened = Boolean(curCls && granted && !req.approve_widening && (
          caps.capabilities.some((c) => !granted.capabilities.includes(c))
          || (caps.reads ?? []).some((r) => !(granted.reads ?? []).includes(r))
          || (caps.writes ?? []).some((w) => !(granted.writes ?? []).includes(w))
        ));
        const ownership = req.data_ownership ?? curCls?.data_ownership ?? { shared_reads: [] };
        const clsBody: ViewClassBody = widened && curCls
          ? { ...curCls, class_version: ver, staged_version: ver }
          : {
              id, slug, title: req.title, description: req.description ?? curCls?.description ?? '',
              icon: req.icon ?? curCls?.icon ?? 'eye', origin: req.origin ?? curCls?.origin ?? 'user',
              ...(req.plugin !== undefined ? { plugin: req.plugin } : curCls?.plugin !== undefined ? { plugin: curCls.plugin } : {}),
              paradigm: req.paradigm ?? curCls?.paradigm ?? 'imp.view@1', class_version: ver, lkg_version: ver,
              ...(curCls && { prev_version: curCls.lkg_version }), spec: req.spec, spec_sha256: sha,
              params_schema: req.params_schema ?? curCls?.params_schema ?? {}, capabilities: caps, granted_manifest: caps,
              data_ownership: ownership, supported_surfaces: req.supported_surfaces ?? curCls?.supported_surfaces ?? ['grid', 'pane', 'page'],
              default_size_slot: req.default_size_slot ?? curCls?.default_size_slot ?? 'md', ring: curCls?.ring ?? 'ring3a',
              trust: curCls?.trust ?? 'sandboxed', tainted: Boolean(req.tainted ?? curCls?.tainted),
              lifecycle: req.deprecated ? 'deprecated' : 'active',
            };
        const revBody: ViewRevisionBody = {
          id: `vrev_${id}_v${ver}`, class_id: id, slug, version: ver, paradigm: clsBody.paradigm, spec: req.spec, spec_sha256: sha,
          params_schema: clsBody.params_schema, capabilities: caps, data_ownership: ownership, staged: widened,
          ...(req.summary && { summary: req.summary }), created_by: viewer, created_at_ms: now,
        };
        const exp = req.expected_version ?? cur?.version ?? 0;
        await sigCommit(opId, [{ NodeVersion: { id, expected: exp } }], [
          { PutNode: { id, tags: ['view_class', `view:slug:${slug}`, `status:${clsBody.lifecycle}`], body: clsBody as unknown as JsonObject } },
          { PutNode: { id: revBody.id, tags: ['view_revision', `view:class:${id}`], body: revBody as unknown as JsonObject } },
          putViewEdge(revBody.id, id, 'revision_of'),
        ], sig);
        return { record: { node_version: exp + 1, owner: cur?.owner || viewer, updated_at_ms: now, class: clsBody }, created: !cur, staged_for_approval: widened };
      });
    },
    async requestClass(r: ViewClassRequestReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewClassRequestResp> {
      if (isOffline()) throw mkErr('E_OFFLINE', 'Unavailable offline. Reconnect to send your view request.');
      const ch = opts.normalizeChannel(r.channel), sv = opts.parseSourceView(r.source_view);
      const msgId = `msg-${opId}`;
      const res = await sigCommit(opId, [], [{
        PutNode: {
          id: msgId, tags: ['message', ...(ch ? [`channel:${ch}`] : [])],
          body: { body: r.body, channel: ch || 'main', client_op_id: opId, ...(sv && { source_view: sv }), created_at: stampFor(opId) },
        },
      }], sig);
      return { ok: true, ...(typeof res['deduped'] === 'boolean' && { deduped: res['deduped'] }), message: { id: msgId, version: 1 } };
    },
    async approveStagedClass(req: ViewClassApproveStagedReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewClassApproveStagedResp> {
      return g1('view_class_approve_staged', isOffline() || req.offline === true, async () => {
        const node = await resolveClassNode(req.class_id, sig);
        if (!node) throw mkErr('E_NOT_FOUND', `view_class '${req.class_id}' not found`, 404);
        const rec = toClassRec(node), revs = await loadRevisions(rec.class.id, sig);
        const stagedRev = revs.find((r) => r.version === req.staged_version);
        if (!stagedRev) throw mkErr('E_NOT_FOUND', `Staged revision v${req.staged_version} not found`, 404);
        const exp = req.expected_version ?? node.version;
        const { staged_version: _sv, ...restCls } = rec.class;
        const nextCls: ViewClassBody = req.reject
          ? restCls
          : { ...restCls, lkg_version: stagedRev.version, class_version: Math.max(rec.class.class_version, stagedRev.version), spec: stagedRev.spec, spec_sha256: stagedRev.spec_sha256, capabilities: stagedRev.capabilities, granted_manifest: stagedRev.capabilities };
        await sigCommit(opId, [{ NodeVersion: { id: rec.class.id, expected: exp } }], [
          { PutNode: { id: rec.class.id, tags: node.tags, body: nextCls as unknown as JsonObject } },
        ], sig);
        return { record: { ...rec, node_version: exp + 1, class: nextCls }, approved: !req.reject, rejected: Boolean(req.reject), applied_version: nextCls.lkg_version };
      });
    },
    async forkClass(req: ViewClassForkReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewClassForkResp> {
      const src = await getClass(req.source_class_id, { ...(req.source_version !== undefined && { version: req.source_version }), includeRevisions: true }, sig);
      const slug = cleanTagSlug(req.new_slug), id = `vc_${slug}`, now = stampFor(opId), viewer = host?.getViewerUserName?.() || 'human:owner';
      const clsBody: ViewClassBody = {
        ...src.record.class, id, slug, title: req.title ?? src.record.class.title,
        description: req.description ?? src.record.class.description, origin: 'user',
        class_version: 1, lkg_version: 1, spec: src.active_spec, spec_sha256: src.active_spec_sha256, lifecycle: 'active',
      };
      const revId = `vrev_${id}_v1`;
      const revBody: ViewRevisionBody = {
        id: revId, class_id: id, slug, version: 1, paradigm: clsBody.paradigm, spec: clsBody.spec, spec_sha256: clsBody.spec_sha256,
        params_schema: clsBody.params_schema, capabilities: clsBody.capabilities, data_ownership: clsBody.data_ownership, staged: false, created_by: viewer, created_at_ms: now,
      };
      await sigCommit(opId, [{ NodeVersion: { id, expected: 0 } }], [
        { PutNode: { id, tags: ['view_class', `view:slug:${slug}`, 'status:active'], body: clsBody as unknown as JsonObject } },
        { PutNode: { id: revId, tags: ['view_revision', `view:class:${id}`], body: revBody as unknown as JsonObject } },
        { PutEdge: { src: id, dst: `node:${src.record.class.id}` as Handle, kind: 'derived_from' } },
      ], sig);
      return { record: { node_version: 1, owner: viewer, updated_at_ms: now, class: clsBody } };
    },
    async revertClass(req: ViewClassRevertReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewClassRevertResp> {
      const det = await getClass(req.class_id, { includeRevisions: true }, sig), cls = det.record.class;
      const targetVer = req.target_version ?? cls.prev_version ?? cls.lkg_version;
      const rev = det.revisions?.find((r) => r.version === targetVer);
      if (!rev) throw mkErr('E_NOT_FOUND', `Revision v${targetVer} not found`, 404);
      const nextVer = cls.class_version + 1, exp = req.expected_version ?? det.record.node_version;
      const nextCls: ViewClassBody = { ...cls, class_version: nextVer, lkg_version: nextVer, prev_version: cls.lkg_version, spec: rev.spec, spec_sha256: rev.spec_sha256 };
      await sigCommit(opId, [{ NodeVersion: { id: cls.id, expected: exp } }], [
        { PutNode: { id: cls.id, tags: ['view_class', `view:slug:${cls.slug}`, `status:${cls.lifecycle}`], body: nextCls as unknown as JsonObject } },
      ], sig);
      return { record: { ...det.record, node_version: exp + 1, class: nextCls }, reverted_to_version: targetVer };
    },
    async deletePlan(req: ViewClassDeletePlanReq, sig: AbortSignal): Promise<ClassDeletionPlan> {
      const det = await getClass(req.class_id, { includeRevisions: true }, sig), c = det.record.class;
      const [insts, anns, sfs, recs, rolls] = await Promise.all([
        listInstances({ includeClosed: false, limit: 200 }, sig),
        listOv('view_annotation', c.id, sig), listOv('view_saved_filter', c.id, sig),
        listOv('view_record', c.id, sig), listOv('view_rollup', c.id, sig),
      ]);
      const liveInsts: LiveInstanceImpact[] = insts.instances.filter((i) => i.instance.class_id === c.id).map((i) => ({
        id: i.instance.id, owner: i.owner, surface: i.instance.surface, workbench_id: i.instance.placement.workbench_id,
        workbench_scope: i.instance.placement.workbench_scope ?? 'personal', pinned: i.instance.placement.pinned, lifecycle: i.instance.lifecycle,
        ...(i.instance.placement.page_slug && { page_slug: i.instance.placement.page_slug }),
      }));
      const planHash = await sha256Hex({ id: c.id, v: det.record.node_version, n: liveInsts.length });
      return {
        class_id: c.id, slug: c.slug, class_version: c.class_version, node_version: det.record.node_version, origin: c.origin, ring: c.ring, door: 'one-way',
        plan_hash: planHash, instance_policy: req.instance_policy ?? 'block_if_active', data_policy: req.data_policy ?? 'retain',
        live_instances: liveInsts, owned_triggers: [], shared_reads_untouched: c.data_ownership.shared_reads,
        registered_surfaces: [...new Set(liveInsts.map((x) => x.surface))],
        owned_data_summary: { view_records: recs.length, view_annotations: anns.length, view_saved_filters: sfs.length, view_rollups: rolls.length, view_revisions: det.revisions?.length ?? 0, estimated_bytes: 0, markdown_paths: [] },
        confirm: { title: `Delete ${c.title}`, summary: `Delete view '${c.slug}' (${liveInsts.length} live instances).`, blast_radius: `${liveInsts.length} instances`, confirm_label: 'Delete view', require_match: c.slug },
      };
    },
    async deleteClass(req: ViewClassDeleteReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewClassDeleteResp> {
      return g1('view_class_delete', isOffline() || req.offline === true, async () => {
        const node = await resolveClassNode(req.class_id, sig);
        if (!node) throw mkErr('E_NOT_FOUND', `view_class '${req.class_id}' not found`, 404);
        const rec = toClassRec(node), ip = req.instance_policy ?? 'block_if_active';
        const live = (await listInstances({ includeClosed: false, limit: 200 }, sig)).instances.filter((i) => i.instance.class_id === rec.class.id);
        if (req.plan_hash) {
          const curHash = await sha256Hex({ id: rec.class.id, v: node.version, n: live.length });
          if (curHash !== req.plan_hash) throw mkErr('E_PLAN_STALE', 'Deletion plan is stale; refresh plan.', 409);
        }
        if (ip === 'block_if_active' && live.length > 0) {
          throw mkErr('E_LIVE_INSTANCES_BLOCKED', `Cannot delete '${rec.class.slug}' with ${live.length} live instances.`, 409);
        }
        const lc: ViewClassLifecycle = req.data_policy === 'purge_now' ? 'deleted' : 'trashed';
        const nextCls: ViewClassBody = { ...rec.class, lifecycle: lc };
        const exp = req.expected_version ?? node.version;
        await sigCommit(opId, [{ NodeVersion: { id: rec.class.id, expected: exp } }], [
          { PutNode: { id: rec.class.id, tags: ['view_class', `view:slug:${rec.class.slug}`, `status:${lc}`], body: nextCls as unknown as JsonObject } },
          { EmitEvent: { kind: 'view.class.deleted', target: rec.class.id, payload: { class_id: rec.class.id, slug: rec.class.slug, lifecycle: lc } } },
        ], sig);
        return {
          class_id: rec.class.id, slug: rec.class.slug, lifecycle: lc, journal_id: `vj_${opId}`, journal_phase: 'completed',
          instance_policy: ip, data_policy: req.data_policy ?? 'retain',
          detached_instance_ids: [], cascaded_instance_ids: [], orphaned_owned_node_ids: [], trashed_owned_node_ids: [],
          purged_owned_node_ids: [], reaped_trigger_ids: [], deregistered_surfaces: [], shared_reads_untouched: rec.class.data_ownership.shared_reads,
        };
      });
    },
    async restoreClass(classId: string, expectedVersion: number | undefined, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewClassRestoreResp> {
      const node = await resolveClassNode(classId, sig);
      if (!node) throw mkErr('E_NOT_FOUND', `view_class '${classId}' not found`, 404);
      const rec = toClassRec(node), exp = expectedVersion ?? node.version;
      const nextCls: ViewClassBody = { ...rec.class, lifecycle: 'active' };
      await sigCommit(opId, [{ NodeVersion: { id: rec.class.id, expected: exp } }], [
        { PutNode: { id: rec.class.id, tags: ['view_class', `view:slug:${rec.class.slug}`, 'status:active'], body: nextCls as unknown as JsonObject } },
        { EmitEvent: { kind: 'view.class.restored', target: rec.class.id, payload: { class_id: rec.class.id } } },
      ], sig);
      return { record: { ...rec, node_version: exp + 1, class: nextCls }, restored_owned_node_ids: [], restored_files: [] };
    },
    listInstances,
    async createInstance(req: ViewInstanceCreateReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewInstanceRecord> {
      const p = await runSimpleOp('inst.create', `vi_${opId.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 48)}`, req as unknown as Record<string, JsonValue>, sig, opId);
      return p['record'] as ViewInstanceRecord;
    },
    async updateInstance(req: ViewInstanceUpdateReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewInstanceRecord> {
      return (await runSimpleOp('inst.update', req.instance_id, req as unknown as Record<string, JsonValue>, sig, opId))['record'] as ViewInstanceRecord;
    },
    async selectInstance(req: ViewInstanceSelectReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewInstanceSelectResp> {
      const p = await runSimpleOp('inst.select', req.instance_id, req as unknown as Record<string, JsonValue>, sig, opId);
      return { record: p['record'] as ViewInstanceRecord, principal: host?.getViewerUserName?.() || 'human:owner', selection: req.selection ?? [] };
    },
    async moveInstance(req: ViewInstanceMoveReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewInstanceMoveResp> {
      const p = await runSimpleOp('inst.move', req.instance_id, req as unknown as Record<string, JsonValue>, sig, opId);
      return { record: p['record'] as ViewInstanceRecord };
    },
    async deleteInstance(req: ViewInstanceDeleteReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewInstanceDeleteResp> {
      const p = await runSimpleOp('inst.delete', req.instance_id, req as unknown as Record<string, JsonValue>, sig, opId);
      return { record: p['record'] as ViewInstanceRecord, paused_trigger_ids: [], reaped_trigger_ids: [] };
    },
    async listAnnotations(req: ViewAnnotationListReq, sig: AbortSignal): Promise<ViewAnnotationListResp> {
      const nodes = await listOv('view_annotation', req.class_id, sig, req.limit ?? 100);
      const annotations: ViewAnnotationItem[] = nodes.map((n) => ({ node_version: n.version, owner: n.owner, annotation: n.body as unknown as ViewAnnotationBody }))
        .filter((x) => x.annotation.lifecycle === 'active' && (!req.instance_id || !x.annotation.instance_id || x.annotation.instance_id === req.instance_id) && (!req.target_id || x.annotation.target_id === req.target_id) && (!req.starred_only || x.annotation.starred === true));
      return { annotations, total_class_annotations: annotations.length, truncated: false };
    },
    async saveAnnotation(req: ViewAnnotationSaveReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewAnnotationSaveResp> {
      const aid = req.annotation_id || `vann_${opId.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 40)}`;
      const p = await runSimpleOp('ann.save', aid, { ...req, annotation_id: aid } as unknown as Record<string, JsonValue>, sig, opId);
      return { item: p['item'] as ViewAnnotationItem, created: !req.annotation_id };
    },
    async deleteAnnotation(req: ViewAnnotationDeleteReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewAnnotationDeleteResp> {
      await runSimpleOp('ann.delete', req.annotation_id, req as unknown as Record<string, JsonValue>, sig, opId);
      return { annotation_id: req.annotation_id, deleted: true };
    },
    async listSavedFilters(req: ViewSavedFilterListReq, sig: AbortSignal): Promise<ViewSavedFilterListResp> {
      const nodes = await listOv('view_saved_filter', req.class_id, sig, req.limit ?? 100);
      const saved_filters: ViewSavedFilterItem[] = nodes.map((n) => ({ node_version: n.version, owner: n.owner, saved_filter: n.body as unknown as ViewSavedFilterBody }))
        .filter((x) => x.saved_filter.lifecycle === 'active' && (!req.instance_id || !x.saved_filter.instance_id || x.saved_filter.instance_id === req.instance_id));
      return { saved_filters, total_class_saved_filters: saved_filters.length, truncated: false };
    },
    async saveSavedFilter(req: ViewSavedFilterSaveReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewSavedFilterSaveResp> {
      const fid = req.filter_id || `vsf_${opId.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 40)}`;
      const p = await runSimpleOp('sf.save', fid, { ...req, filter_id: fid } as unknown as Record<string, JsonValue>, sig, opId);
      return { item: p['item'] as ViewSavedFilterItem, created: !req.filter_id };
    },
    async deleteSavedFilter(req: ViewSavedFilterDeleteReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewSavedFilterDeleteResp> {
      await runSimpleOp('sf.delete', req.filter_id, req as unknown as Record<string, JsonValue>, sig, opId);
      return { filter_id: req.filter_id, deleted: true };
    },
    async listRecords(req: ViewRecordListReq, sig: AbortSignal): Promise<ViewRecordListResp> {
      const nodes = await listOv('view_record', req.class_id, sig, req.limit ?? 100);
      const records: ViewRecordItem[] = nodes.map((n) => ({ node_version: n.version, owner: n.owner, record: n.body as unknown as ViewRecordBody }))
        .filter((x) => x.record.lifecycle === 'active' && (!req.collection || x.record.collection === req.collection));
      return { records, total_class_rows: records.length, truncated: false };
    },
    async saveRecord(req: ViewRecordSaveReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewRecordSaveResp> {
      const rid = req.record_id || `vrec_${opId.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 40)}`;
      const p = await runSimpleOp('rec.save', rid, { ...req, record_id: rid } as unknown as Record<string, JsonValue>, sig, opId);
      return { item: p['item'] as ViewRecordItem, created: !req.record_id, total_class_rows: 1 };
    },
    async deleteRecord(req: ViewRecordDeleteReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewRecordDeleteResp> {
      await runSimpleOp('rec.delete', req.record_id, req as unknown as Record<string, JsonValue>, sig, opId);
      return { record_id: req.record_id, deleted: true };
    },
    async listRollups(req: ViewRollupListReq, sig: AbortSignal): Promise<ViewRollupListResp> {
      const nodes = await listOv('view_rollup', req.class_id, sig, req.limit ?? 100);
      const rollups: ViewRollupItem[] = nodes.map((n) => ({ node_version: n.version, owner: n.owner, rollup: n.body as unknown as ViewRollupBody }))
        .filter((x) => x.rollup.lifecycle === 'active' && (!req.instance_id || !x.rollup.instance_id || x.rollup.instance_id === req.instance_id));
      return { rollups, total_class_rollups: rollups.length, truncated: false };
    },
    async listTriggers(req: ViewTriggerListReq, sig: AbortSignal): Promise<ViewTriggerListResp> {
      const tags = req.class_id ? ['cron_trigger', `view:class:${req.class_id}`] : ['cron_trigger'];
      const res = await sigRead({ Nodes: { tags, limit: req.limit ?? 100 } }, sig);
      const triggers: ViewTriggerItem[] = (isArr(res['Nodes']) ? res['Nodes'] : []).flatMap((x) => {
        const n = mkNode(x);
        return n ? [{ ...n.body, trigger_id: n.id, node_version: n.version, owner: n.owner } as unknown as ViewTriggerItem] : [];
      });
      return { triggers, truncated: false };
    },
    async setTriggerPresence(req: ViewTriggerPresenceReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewTriggerPresenceResp> {
      const key = `state:${host?.getViewerUserName?.() || 'human'}:view_presence:${req.instance_id}`;
      await sigCommit(opId, [], [{
        PutNode: { id: key, tags: ['view_presence'], body: { instance_id: req.instance_id, client_id: req.client_id, subscribed: req.subscribed, updated_at_ms: stampFor(opId) } },
      }], sig);
      return { instance_id: req.instance_id, class_id: '', woke_trigger_ids: [], slept_trigger_ids: [], triggers: [] };
    },
    async deleteTrigger(req: ViewTriggerDeleteReq, sig: AbortSignal, opId = opts.mintOpId()): Promise<ViewTriggerDeleteResp> {
      await sigCommit(opId, req.expected_version !== undefined ? [{ NodeVersion: { id: req.trigger_id, expected: req.expected_version } }] : [], [{ DeleteNode: { id: req.trigger_id } }], sig);
      return { trigger_id: req.trigger_id, deleted: true };
    },
    async renderView(req: ViewRenderReq, sig: AbortSignal): Promise<ViewRenderResp> {
      let clsRec: ViewClassRecord | undefined;
      let spec: JsonObject | undefined;
      let sha = '';
      let ver = req.version ?? 1;
      let tainted = false;
      let frozen = false;
      let paradigm: ViewParadigm = 'imp.view@1';
      if (req.class_id) {
        const det = await getClass(req.class_id, { ...(req.version !== undefined && { version: req.version }), includeRevisions: req.version !== undefined }, sig);
        clsRec = det.record; spec = det.active_spec; sha = det.active_spec_sha256; ver = det.active_version;
        paradigm = clsRec.class.paradigm; tainted = clsRec.class.tainted || clsRec.class.ring === 'ring3b';
      } else if (req.instance_id) {
        const n = mkNode((await sigRead({ Node: { id: req.instance_id } }, sig))['Node']);
        if (!n) throw mkErr('E_NOT_FOUND', `view_instance '${req.instance_id}' not found`, 404);
        const inst = n.body as unknown as ViewInstanceBody;
        if (inst.detached_snapshot) {
          frozen = true; tainted = true; spec = inst.detached_snapshot.frozen_document; ver = inst.detached_snapshot.source_class_version;
          paradigm = spec['schemaVersion'] === 1 && (isRec(spec['root']) || (typeof spec['root'] === 'string' && isArr(spec['nodes']))) ? 'imp.doc@1' : typeof spec['content'] === 'string' ? 'imp.markdown@1' : 'imp.view@1';
        } else {
          const tv = req.version ?? inst.pinned_class_version;
          const det = await getClass(inst.class_id, { ...(tv !== undefined && { version: tv }), includeRevisions: true }, sig);
          clsRec = det.record; spec = det.active_spec; sha = det.active_spec_sha256; ver = det.active_version;
          paradigm = clsRec.class.paradigm; tainted = clsRec.class.tainted || clsRec.class.ring === 'ring3b';
        }
      }
      if (!spec) throw mkErr('E_NOT_FOUND', 'View spec not found', 404);
      const nonCacheable = hasSpecRpc(spec) || Boolean(clsRec && !isClassRenderCacheable(clsRec.class));
      const ret = (r: ViewRenderResp): ViewRenderResp => { if (nonCacheable) nonCacheableRenders.add(r); return r; };
      if (paradigm === 'imp.frame@1') {
        if (tainted) throw mkErr('E_TAINT_BLOCKED', 'E_TAINT_BLOCKED: tainted frame forbidden.', 403);
        const proto: FrameProtocol = spec['protocol'] === 'mcp-apps' ? 'mcp-apps' : 'imp';
        const srcUrl = typeof spec['src_url'] === 'string' ? spec['src_url'] : (typeof spec['entry'] === 'string' && !spec['module_ts'] ? spec['entry'] : undefined);
        return ret({
          paradigm, spec_sha256: sha, version: ver, tainted: false, frozen, protocol: proto,
          ...(typeof spec['title'] === 'string' && { title: spec['title'] }),
          ...(typeof spec['module_ts'] === 'string' && { src_module: spec['module_ts'] }),
          ...(typeof spec['src_html'] === 'string' && { src_html: spec['src_html'] }),
          ...(srcUrl !== undefined && { src_url: srcUrl }),
        });
      }
      if (paradigm === 'imp.markdown@1') {
        return ret({
          paradigm, spec_sha256: sha, version: ver, tainted, frozen,
          markdown: strOf(spec['content']),
          ...(typeof spec['title'] === 'string' && { title: spec['title'] }),
          ...(typeof spec['empty_label'] === 'string' && { empty_label: spec['empty_label'] }),
        });
      }
      if (paradigm === 'imp.doc@1') {
        const doc = spec as unknown as UiDocument;
        const docTaint = tainted || frozen || doc.capabilities?.tainted === true;
        return ret({ paradigm, spec_sha256: sha, version: ver, tainted: docTaint, frozen, ui_document: docTaint ? clampDocReadOnly(doc) : doc });
      }
      const preForm: Record<string, JsonValue> = {};
      if (isRec(spec['sources'])) {
        for (const [sName, sVal] of Object.entries(spec['sources'])) {
          if (isRec(sVal) && isRec(sVal['read']) && (isRec(sVal['read']['Node']) || isRec(sVal['read']['Edges']) || isRec(sVal['read']['TagCounts']))) {
            const rr = await sigRead(sVal['read'], sig).catch((): Record<string, unknown> => ({}));
            const val = rr['Edges'] ?? rr['TagCounts'] ?? (rr['Node'] ? [rr['Node']] : []);
            preForm[`src_${sName}`] = val as JsonValue;
          }
        }
      }
      const ui_document = compileViewSpecClient(spec, clsRec?.class.id ?? req.class_id ?? 'view', clsRec?.class, req.mode ?? 'widget', tainted, frozen, preForm);
      return ret({ paradigm: 'imp.view@1', spec_sha256: sha, version: ver, tainted, frozen, ui_document });
    },
    async callWidgetAction(req: { readonly clientOpId: string; readonly commandId: string; readonly method: string; readonly args: JsonObject; readonly door: string; readonly signal?: AbortSignal }, ao?: { readonly classId?: string; readonly tainted?: boolean; readonly confirmed?: boolean }): Promise<unknown> {
      if (ao?.tainted && req.door !== 'read') throw mkErr('E_TAINT_BLOCKED', `Tainted view cannot run '${req.commandId}'.`, 403);
      if (req.door === 'one-way' && isOffline()) throw mkErr('E_OFFLINE_ONE_WAY', `E_OFFLINE_ONE_WAY: '${req.commandId}' is blocked while offline.`);
      const [plugin, kind, ...rest] = req.method.split('.'), action = rest.join('.');
      if (!plugin || !kind || !action || !/^[a-z][a-z0-9_-]{0,62}$/.test(plugin) || !/^[a-z][a-z0-9_-]{0,62}$/.test(kind)) {
        throw mkErr('E_INVALID_ACTION', `Invalid action '${req.method}'`, 400);
      }
      const sig = req.signal ?? new AbortController().signal;
      const door = req.door === 'one-way' || req.door === 'one_way' ? 'one_way' : req.door === 'read' ? 'read' : 'two_way';
      const viewer = host?.getViewerUserName?.() || 'human:owner';
      const normViewer = viewer.includes(':') ? viewer : `human:${viewer}`;
      let res: Record<string, unknown> = {};
      const transport: SyncTransport = {
        connect() {},
        read() { return Promise.reject(new Error('Unsupported read')); },
        async commit(cr, commitSig): Promise<TransportCommitResult> {
          res = await sigCommit(cr.clientOpId, cr.preconditions, cr.ops, commitSig);
          const headSeq = typeof res['head_seq'] === 'number' ? res['head_seq'] : 0;
          return { ok: true, headSeq, ...(res['deduped'] === true ? { deduplicated: true } : {}) };
        },
      };
      const params: JsonObject = {
        ...req.args,
        ...(ao?.classId !== undefined ? { class_id: ao.classId } : {}),
        ...(ao?.confirmed ? { confirmed: true } : {}),
      };
      await dispatchCommand(transport, {
        storeId: sid() || 'default',
        op: req.method,
        door,
        params,
        clientOpId: req.clientOpId,
        extraTags: [`door:${req.door}`, `plugin:${plugin}`],
        ...(door === 'one_way' && ao?.confirmed
          ? { approval: { approvedBy: normViewer, approvalRef: 'inline-confirmed', approvedAtMs: stampFor(req.clientOpId) } }
          : {}),
      }, sig);
      return res;
    },
  };
}
