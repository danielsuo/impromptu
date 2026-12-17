/** Typed contracts for `ui/widgets/branches/` (`CL-12B` Thread Forking & Branch Lineage UI). */

/** Structured branch summary matching `impromptu_store::BranchSummary`. */
export interface BranchSummary {
  readonly summary: string;
  readonly lessons?: readonly string[];
  readonly abandoned_attempts?: readonly string[];
  readonly open_questions?: readonly string[];
}

/** Branch node metadata returned by `/api/threads/branches` and lineage endpoints. */
export interface BranchNodeSummary {
  readonly id: string;
  readonly kind: string;
  readonly node_version: number;
  readonly owner: string;
  readonly parent_id?: string | null;
  readonly branch_anchor?: string | null;
  readonly title: string;
  readonly summary?: BranchSummary | null;
  readonly wake_targets: readonly string[];
  readonly isolated: boolean;
  readonly isolated_branch: boolean;
  readonly anchor_cutoff_at?: number | null;
  readonly anchor_cutoff_counter?: number | null;
  readonly anchor_cutoff_id?: string | null;
  readonly anchor_cutoff_empty?: boolean | null;
  readonly updated_ms: number;
}

/** One ancestor hop in `BranchLineage.hops`. */
export interface BranchHop {
  readonly branch_id: string;
  readonly parent_id: string;
  readonly branch_anchor?: string | null;
  readonly title?: string | null;
  readonly summary?: BranchSummary | null;
  readonly wake_targets?: readonly string[];
}

/** Ancestor lineage payload returned by `branch_lineage`. */
export interface BranchLineageData {
  readonly branch_id: string;
  readonly root_id: string;
  readonly hops: readonly BranchHop[];
  readonly inherited_summaries: readonly BranchSummary[];
}

/** Stitched timeline message returned by `GET /api/threads/{id}/lineage`. */
export interface LineageMessage {
  readonly id: string;
  readonly thread_id?: string | null;
  readonly sender: string;
  readonly text: string;
  readonly created_at: number;
  readonly inherited: boolean;
  readonly is_root?: boolean;
}

/** Full response from `GET /api/threads/{id}/lineage`. */
export interface ThreadLineageResponse {
  readonly ok: boolean;
  readonly store_id: string;
  readonly id: string;
  readonly is_branch: boolean;
  readonly node_version: number;
  readonly branch?: BranchNodeSummary | null;
  readonly lineage: BranchLineageData;
  readonly children: readonly BranchNodeSummary[];
  readonly tree_branches: readonly BranchNodeSummary[];
  readonly messages: readonly LineageMessage[];
}

/** Response from `POST /api/threads/{id}/fork`. */
export interface ThreadForkResponse {
  readonly ok: boolean;
  readonly store_id: string;
  readonly branch: BranchNodeSummary;
  readonly lineage: BranchLineageData;
  readonly tree_branches: readonly BranchNodeSummary[];
}

/** Public controller API for the collapsible Thread Branches & Forking drawer. */
export interface BranchesPaneApi {
  readonly open: (opts?: {
    threadId?: string;
    anchorId?: string;
    mode?: 'lineage' | 'fork';
  }) => Promise<void>;
  readonly close: () => void;
  readonly toggle: () => void;
  readonly isOpen: () => boolean;
  readonly refresh: () => Promise<void>;
  readonly activeId: () => string | null;
}

/** Host adapter injected by `ui/widgets/bar/` (zero direct `window.*` globals). */
export interface BranchesHostAdapter {
  readonly registerWidget: (desc: WidgetDescriptor) => void;
  readonly api: <T = unknown>(
    path: string,
    init?: ApiRequestOptions,
  ) => Promise<T>;
  readonly toast: (msg: string, level?: ToastLevel) => void;
  readonly getStoreId?: () => string | null;
  readonly getActiveThreadId?: () => string | null;
}
