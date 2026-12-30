// Dev-only Lookbook fixture for <imp-diff-view> (clients/web/SPEC.md).
// Never packed into production clients/web/dist/asset_manifest.json.
import {
  type DiffViewBlameSpan,
  type DiffViewHunk,
  type DiffViewMode,
  IMP_DIFF_VIEW_TAG,
  type ImpDiffView,
} from '../../components/diff_view';
import '../../components/diff_view';

export const SAMPLE_HUNKS: readonly DiffViewHunk[] = Object.freeze([
  {
    hunk_id: 'h:0123456789abcdef',
    old_start: 12,
    old_count: 5,
    new_start: 12,
    new_count: 6,
    header_symbol: 'export function clampRange',
    lines: [
      { kind: 'context', old_line: 12, new_line: 12, text: 'export function clampRange(value: number, lo: number, hi: number): number {' },
      { kind: 'del', old_line: 13, text: '  if (value < lo) return lo; // lower bound' },
      { kind: 'add', new_line: 13, text: '  if (!Number.isFinite(value)) return lo;' },
      { kind: 'add', new_line: 14, text: '  if (value <= lo) return lo; // lower bound' },
      { kind: 'del', old_line: 14, text: '  return value > hi ? hi : value;' },
      { kind: 'add', new_line: 15, text: '  return value >= hi ? hi : value;' },
      { kind: 'context', old_line: 15, new_line: 16, text: '}' },
      { kind: 'context', old_line: 16, new_line: 17, text: '' },
    ],
  },
  {
    hunk_id: 'h:fedcba9876543210',
    old_start: 62,
    old_count: 3,
    new_start: 63,
    new_count: 3,
    header_symbol: 'export const DEFAULT_LIMIT',
    lines: [
      { kind: 'context', old_line: 62, new_line: 63, text: '// Maximum items buffered per batch.' },
      { kind: 'del', old_line: 63, text: 'export const DEFAULT_LIMIT = 64;' },
      { kind: 'add', new_line: 64, text: 'export const DEFAULT_LIMIT = 128;' },
      { kind: 'context', old_line: 64, new_line: 65, text: 'export const MIN_LIMIT = 1;' },
    ],
  },
]);

export const SAMPLE_BLAME: readonly DiffViewBlameSpan[] = Object.freeze([
  { side: 'new', start: 12, end: 17, commit: 'a1b2c3d4', author: 'Ada', summary: 'Guard non-finite input' },
  { side: 'old', start: 12, end: 16, commit: '9f8e7d6c', author: 'Grace', summary: 'Initial clamp helper' },
  { side: 'new', start: 63, end: 65, commit: '4c5d6e7f', author: 'Linus', summary: 'Double batch limit' },
]);

export interface DiffViewFixtureOptions {
  readonly mode?: DiffViewMode;
  readonly wrap?: boolean;
  readonly showBlame?: boolean;
  readonly contextAvailable?: boolean;
}

export const diffViewFixture = {
  tag: IMP_DIFF_VIEW_TAG,
  title: 'Diff View',
  cohort: 'S' as const,
  states: ['rest', 'selected', 'disabled', 'empty'] as const,
  sizes: ['md'] as const,
  render(
    host: HTMLElement,
    options: DiffViewFixtureOptions = {},
  ): { readonly element: ImpDiffView; dispose(): void } {
    const el = host.ownerDocument.createElement(IMP_DIFF_VIEW_TAG) as ImpDiffView;
    el.language = 'ts';
    el.mode = options.mode ?? 'unified';
    el.wrap = Boolean(options.wrap);
    el.showBlame = Boolean(options.showBlame);
    el.contextAvailable = options.contextAvailable ?? true;
    el.totalOldLines = 96;
    el.totalNewLines = 97;
    el.blame = SAMPLE_BLAME;
    el.hunks = SAMPLE_HUNKS;
    host.appendChild(el);
    return { element: el, dispose(): void { el.remove(); } };
  },
};

export default diffViewFixture;
