/** Typed contracts for `ui/widgets/aux/` (Versioned Artifacts & Collapsible Aux Pane). */

/** Artifact category supported by `/api/artifacts`. */
export type AuxArtifactKind =
  | 'doc'
  | 'report'
  | 'plot'
  | 'dataset'
  | 'snapshot'
  | 'decision'
  | 'runbook'
  | 'note'
  | 'artifact';

/** Artifact rendering format supported by `/api/artifacts`. */
export type AuxArtifactFormat = 'markdown' | 'plot-json' | 'html' | 'json' | 'text';

/** Lightweight artifact header returned by `GET /api/artifacts`. */
export interface AuxArtifactHeader {
  readonly id: string;
  readonly kind: AuxArtifactKind | string;
  readonly format: AuxArtifactFormat | string;
  readonly title: string;
  readonly summary: string;
  readonly version: number;
  readonly latest_version?: number;
  readonly author: string;
  readonly tags: readonly string[];
  readonly links?: Record<string, unknown>;
  readonly blob_id?: string | null;
  readonly blob_url?: string | null;
  readonly created_ms: number;
  readonly updated_ms: number;
}

/** Single historical revision summary in `AuxArtifactDetail.versions`. */
export interface AuxArtifactVersionMeta {
  readonly version: number;
  readonly title: string;
  readonly summary: string;
  readonly format: string;
  readonly author: string;
  readonly created_ms: number;
}

/** Full artifact response returned by `GET /api/artifacts/{id}`. */
export interface AuxArtifactDetail extends AuxArtifactHeader {
  readonly body: string;
  readonly versions: readonly AuxArtifactVersionMeta[];
}

/** Public `IMP_AUX` controller API exposed to the shell and deep-link chips. */
export interface AuxPaneApi {
  readonly open: (artifactId?: string, version?: number) => Promise<void>;
  readonly close: () => void;
  readonly toggle: () => void;
  readonly isOpen: () => boolean;
  readonly openArtifact: (artifactId: string, version?: number) => Promise<void>;
  readonly openBlob: (blobSha256: string, label?: string) => Promise<void>;
  readonly refresh: () => Promise<void>;
}

/** Host adapter passed to `registerAuxFeature` (zero direct `window.*` globals). */
export interface AuxHostAdapter {
  readonly registerWidget: (desc: WidgetDescriptor) => void;
  readonly api: <T = unknown>(path: string, init?: ApiRequestOptions) => Promise<T>;
  readonly toast: (msg: string, level?: ToastLevel) => void;
  readonly getStoreId?: () => string | null;
  readonly onOpenChange?: (open: boolean) => void;
}
