/** Typed contracts for `ui/widgets/inbox/` (`CL-7B` + Unified Multi-Surface Inbox UI). */

/** Category discriminator for unified Inbox items. */
export type InboxKind =
  | 'input_request'
  | 'tool_access_request'
  | 'review_request'
  | 'digest'
  | (string & {});

/** Explicit blocked reason passed by plugins or surfaced by Inbox items. */
export type BlockedKind =
  | 'input_request'
  | 'tool_access_request'
  | 'review_request'
  | 'digest'
  | 'one_way_gate'
  | 'tainted_surface'
  | 'elevation'
  | (string & {});

/** Per-category pending item counts returned by `GET /api/inbox`. */
export interface InboxKindCounts {
  readonly input_request: number;
  readonly tool_access_request: number;
  readonly review_request: number;
  readonly digest: number;
}

/** Single unified Store Inbox / Review / Digest item returned by `GET /api/inbox`. */
export interface InboxItem {
  readonly id: string;
  readonly node_version: number;
  readonly source_kind?: string | null;
  readonly kind: InboxKind;
  readonly inbox_kind: InboxKind;
  readonly blocked_kind?: BlockedKind | null;
  readonly status: 'pending' | 'responded' | 'cancelled' | 'resolved' | string;
  readonly agent: string;
  readonly title?: string | null;
  readonly prompt: string;
  readonly summary?: string | null;
  readonly target_ref?: string | null;
  readonly source?: string | null;
  readonly input_schema?: Record<string, unknown> | null;
  readonly accept_media?: readonly string[] | null;
  readonly timeout_ms?: number | null;
  readonly scope?: string | null;
  readonly tool?: string | null;
  readonly reason?: string | null;
  readonly choices?: readonly string[] | null;
  readonly reviewers?: readonly string[] | null;
  readonly reviews?: ReadonlyArray<Record<string, unknown>> | null;
  readonly required_approvals?: number | null;
  readonly verdict?: string | null;
  readonly comment?: string | null;
  readonly response?: Record<string, unknown> | null;
  readonly responded_by?: string | null;
  readonly responded_ms?: number | string | null;
  readonly updated_ms: number;
}

/** Response envelope returned by `GET /api/inbox`. */
export interface InboxListResponse {
  readonly ok: boolean;
  readonly store_id: string;
  readonly pending_count: number;
  readonly pending_input_count: number;
  readonly by_kind?: InboxKindCounts;
  readonly count: number;
  readonly items: readonly InboxItem[];
}

/** Optional filter/focus options when opening the unified Inbox drawer. */
export interface InboxOpenOptions {
  readonly itemId?: string;
  readonly kind?: InboxKind | 'all';
  readonly blockedKind?: BlockedKind;
}

/** Plugin/UI prompt payload routed through `ctx.ui` with an optional `blockedKind`. */
export interface InboxBlockedPromptRequest {
  readonly prompt?: string;
  readonly title?: string;
  readonly blockedKind?: BlockedKind;
  readonly kind?: InboxKind | 'all';
  readonly itemId?: string;
}

/** Uploaded attachment referencing a content-addressed `/api/blobs/{sha256}`. */
export interface InboxUploadedMedia {
  readonly blob_sha256: string;
  readonly mime_type: string;
  readonly filename: string;
  readonly uri: string;
}

/** Public controller API for the unified Inbox drawer. */
export interface InboxPaneApi {
  readonly open: (itemIdOrOpts?: string | InboxOpenOptions) => Promise<void>;
  readonly close: () => void;
  readonly toggle: () => void;
  readonly isOpen: () => boolean;
  readonly refresh: () => Promise<void>;
  readonly pendingCount: () => number;
  readonly setKindFilter: (kind: InboxKind | 'all') => void;
  readonly promptBlocked: (req: InboxBlockedPromptRequest) => Promise<void>;
}

/** Host adapter passed to `registerInboxFeature` (zero direct `window.*` globals). */
export interface InboxHostAdapter {
  readonly registerWidget: (desc: WidgetDescriptor) => void;
  readonly api: <T = unknown>(
    path: string,
    init?: ApiRequestOptions,
  ) => Promise<T>;
  readonly uploadBlob: (
    file: File,
    storeId: string | null,
  ) => Promise<InboxUploadedMedia>;
  readonly toast: (msg: string, level?: ToastLevel) => void;
  readonly getStoreId?: () => string | null;
  readonly onPendingChange?: (pendingCount: number) => void;
}
