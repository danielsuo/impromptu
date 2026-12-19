// Dev-only Lookbook & 100k Virtualization / Craft fixture for <imp-table> (ui/SPEC.md §§2.5, 7.2.3, 7.3 #86, 8.1).
// Never packed into production ui/dist/asset_manifest.json.

import {
  IMP_TABLE_TAG,
  type ImpTable,
  type QueryCompleteness,
  type QueryResult,
  type TableColumn,
  type TableSelectionMode,
  defineTable,
} from '../../components/table';

export interface SampleRow {
  readonly id: string;
  readonly name: string;
  readonly group: string;
  readonly share: number | null;
  readonly latency: number | null;
  readonly memory: number | null;
  readonly note: string;
  readonly status: string;
}

export interface TableFixtureOptions {
  readonly rowCount?: number;
  readonly selection?: TableSelectionMode;
  readonly completeness?: QueryCompleteness;
  readonly hasMore?: boolean;
  readonly loading?: boolean;
  readonly error?: string | null;
  readonly includeEdgeValues?: boolean;
}

export interface TableFixtureCase {
  readonly id: string;
  readonly title: string;
  readonly mount: (container: HTMLElement) => { readonly element: ImpTable<SampleRow>; readonly destroy: () => void };
}

const GROUPS = ['alpha', 'beta', 'gamma', 'delta'] as const;
const STATUSES = ['ready', 'active', 'idle', 'paused'] as const;

export const SAMPLE_COLUMNS: readonly TableColumn<SampleRow>[] = [
  { id: 'name', header: 'Name', width: 168, minWidth: 112, maxWidth: 320, pin: 'start', sortable: true },
  { id: 'group', header: 'Group', width: 120, sortable: true, editable: true },
  { id: 'share', header: 'Utilization', field: 'share', width: 132, format: 'percent', sortable: true },
  { id: 'latency', header: 'Latency', width: 132, format: 'duration', sortable: true },
  { id: 'memory', header: 'Memory', width: 140, format: 'iec', sortable: true },
  { id: 'note', header: 'Notes', width: 'flex', minWidth: 180, editable: true },
  { id: 'status', header: 'Status', width: 120, pin: 'end', sortable: true },
];

/** Deterministic zero-network dataset generator (supports 0 to 100,000+ rows). */
export function buildSampleRows(count: number, includeEdgeValues = false): SampleRow[] {
  const rows = new Array<SampleRow>(count);
  for (let i = 0; i < count; i++) {
    const edgeNull = includeEdgeValues && i % 7 === 3;
    const edgeNan = includeEdgeValues && i % 11 === 5;
    rows[i] = {
      id: `row-${i}`,
      name: `Item ${i + 1}`,
      group: GROUPS[i % GROUPS.length]!,
      share: edgeNull ? null : edgeNan ? Number.NaN : ((i * 17) % 101) / 100,
      latency: edgeNull ? null : ((i * 37) % 2400) + 4,
      memory: edgeNull ? null : ((i % 64) + 1) * 1024 * 1024,
      note: `Entry ${i + 1} in ${GROUPS[i % GROUPS.length]!}`,
      status: STATUSES[i % STATUSES.length]!,
    };
  }
  return rows;
}

export function mountTableFixture(
  container: HTMLElement,
  opts: TableFixtureOptions = {},
): { readonly element: ImpTable<SampleRow>; readonly destroy: () => void } {
  defineTable();
  const doc = container.ownerDocument;
  const el = doc.createElement(IMP_TABLE_TAG) as ImpTable<SampleRow>;
  el.setAttribute('aria-label', 'Records');
  el.dataset['key'] = 'gallery-table';
  el.style.blockSize = '360px';
  el.style.inlineSize = '100%';
  el.columns = SAMPLE_COLUMNS;
  el.selection = opts.selection ?? 'multi';
  el.loading = opts.loading ?? false;
  el.error = opts.error ?? null;

  const items = buildSampleRows(opts.rowCount ?? 120, opts.includeEdgeValues ?? true);
  if (opts.completeness) {
    const hasMore = opts.hasMore ?? opts.completeness !== 'complete';
    const qr: QueryResult<SampleRow> = {
      items,
      completeness: opts.completeness,
      totalKnown: items.length,
      totalExact: opts.completeness === 'complete' && !hasMore ? items.length : null,
      hasMore,
      nextCursor: hasMore ? `cursor-${items.length}` : null,
    };
    el.rows = qr;
  } else {
    el.rows = items;
  }

  container.append(el);
  return { element: el, destroy: () => el.remove() };
}

export const tableFixture = {
  tag: IMP_TABLE_TAG,
  title: 'Table',
  exemplar: 11,
  cases: [
    { id: 'standard', title: 'Pinned start/end, 3-state multi-sort, inline edit, null & NaN', mount: (c) => mountTableFixture(c) },
    { id: 'virtual-100k', title: '100,000-row virtualized grid (60fps, < 120 DOM rows)', mount: (c) => mountTableFixture(c, { rowCount: 100_000, includeEdgeValues: false }) },
    { id: 'partial-cache', title: 'Partial cache completeness + load-more footer', mount: (c) => mountTableFixture(c, { rowCount: 40, completeness: 'partial-cache', hasMore: true }) },
    { id: 'complete-exact', title: 'Exact complete QueryResult footer', mount: (c) => mountTableFixture(c, { rowCount: 40, completeness: 'complete', hasMore: false }) },
    { id: 'empty', title: 'Empty state (0 rows)', mount: (c) => mountTableFixture(c, { rowCount: 0 }) },
    { id: 'loading', title: 'Loading state (aria-busy)', mount: (c) => mountTableFixture(c, { rowCount: 0, loading: true }) },
    { id: 'error', title: 'Error state (role=alert)', mount: (c) => mountTableFixture(c, { rowCount: 0, error: 'Connection timed out while reading page.' }) },
  ] satisfies readonly TableFixtureCase[],
} as const;

export default tableFixture;
