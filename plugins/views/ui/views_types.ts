// plugins/views/ui/views_types.ts — Wire contracts matching plugins/views/src/model.rs
// and the Views UI runtime (specs/views.md M2). Zero runtime code, strict types.

import type { FrameHostBridge, FrameProtocol } from '@imp/components/frame';
import type { ImpClient } from '@imp/core/host/client';
import type { ViewportTier } from '@imp/core/layout';
import type { JsonObject, JsonValue, MountMode, UiDocument, UiState } from '@imp/core/mount';
import type { ReadonlySignal } from '@imp/core/reactive';
import type { InboundSyncEvent, OutboxActionExecutor } from '@imp/core/state';

export type { FrameProtocol, JsonObject, JsonValue, MountMode, UiDocument, ViewportTier };

export type ViewOrigin = 'builtin' | 'plugin' | 'user' | 'workspace_repo';
export type ViewParadigm = 'imp.view@1' | 'imp.doc@1' | 'imp.frame@1' | 'imp.markdown@1';
export type ViewTrustRing = 'ring1a' | 'ring1b' | 'ring2' | 'ring3a' | 'ring3b';
export type ViewBrowserTrust = 'first-party' | 'sandboxed';
export type ViewSurface = 'inline' | 'split' | 'pane' | 'grid' | 'page' | 'glance';
export type SizeSlot = 'sm' | 'md' | 'lg';
export type PageNavMode = 'primary' | 'none';
export type ViewClassLifecycle = 'active' | 'deprecated' | 'trashed' | 'deleted';
export type ViewInstanceLifecycle = 'constructing' | 'active' | 'soft_closed' | 'closed';
export type UpgradePolicy = 'follow_latest' | 'pin_version';
export type ParamType = 'string' | 'number' | 'boolean' | 'string_list';
export type InstanceDeletionPolicy = 'block_if_active' | 'detach_snapshot' | 'cascade_remove';
export type DataDeletionPolicy = 'retain' | 'export_then_purge' | 'trash_then_purge' | 'purge_now';
export type WorkspaceScope = 'personal' | 'shared';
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
  readonly param_migrations?: readonly JsonObject[];
  readonly capabilities: ViewCapabilityManifest;
  readonly granted_manifest: ViewCapabilityManifest;
  readonly data_ownership: DataOwnershipSpec;
  readonly federated_store_badge?: boolean;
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
  readonly param_migrations?: readonly JsonObject[];
  readonly capabilities: ViewCapabilityManifest;
  readonly data_ownership: DataOwnershipSpec;
  readonly staged: boolean;
  readonly summary?: string;
  readonly created_by: string;
  readonly created_at_ms: number;
}

export interface ViewPlacement {
  readonly workspace_id: string;
  readonly workspace_scope?: WorkspaceScope;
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
  readonly workspace_id: string;
  readonly workspace_scope: WorkspaceScope;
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
  readonly revisions?: readonly ViewRevisionBody[];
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
  readonly deregistered_surfaces: readonly string[];
  readonly shared_reads_untouched: readonly SharedSourceRef[];
  readonly trash_path?: string;
  readonly trash_expires_ms?: number;
  readonly export_path?: string;
}

export interface ViewClassRestoreResp {
  readonly record: ViewClassRecord;
  readonly restored_owned_node_ids: readonly string[];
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
  readonly workspace_id: string;
  readonly workspace_scope?: WorkspaceScope;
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
}

export interface ViewInstanceUpdateReq {
  readonly instance_id: string;
  readonly title_override?: string;
  readonly clear_title_override?: boolean;
  readonly upgrade_policy?: UpgradePolicy;
  readonly pinned_class_version?: number;
  readonly param_values?: JsonObject;
  readonly filter_state?: JsonObject;
  readonly expected_version?: number;
}

export interface ViewInstanceMoveReq {
  readonly instance_id: string;
  readonly surface?: ViewSurface;
  readonly workspace_id?: string;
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
}

export interface ViewRenderReq {
  readonly class_id?: string;
  readonly instance_id?: string;
  readonly version?: number;
  readonly mode?: MountMode;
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
  readonly v: 1;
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

export interface ViewsWidgetHost {
  readonly client?: ViewsHttpClient;
  readonly signal?: AbortSignal;
  readonly document?: Document;
  readonly view?: ReadonlySignal<string>;
  readonly state?: UiState;
  readonly offlineCache?: ViewsOfflineCacheLike | null;
  readonly frameBridge?: FrameHostBridge;
  readonly subscribeStoreDelta?: ViewsSubscribeStoreDelta;
  readonly getStoreId?: () => string;
  readonly getSetting?: (path: string) => unknown;
  readonly getViewerUserName?: () => string;
  readonly navigate?: (params: Record<string, unknown>, opts?: { readonly replace?: boolean }) => void;
  readonly refreshPages?: () => Promise<void>;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, sig?: AbortSignal) => () => void;
}
