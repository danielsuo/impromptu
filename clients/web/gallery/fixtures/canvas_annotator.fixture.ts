// Dev-only Lookbook fixture for <imp-canvas-annotator> (clients/web/SPEC.md).
// Never packed into production clients/web/dist/asset_manifest.json.

import {
  ANNOTATOR_TOOLS,
  type AnnotatorShape,
  type AnnotatorTool,
  IMP_CANVAS_ANNOTATOR_TAG,
  type ImpCanvasAnnotator,
} from '../../components/canvas_annotator';
import '../../components/canvas_annotator';
import { getResolvedTheme } from '../../theme/index';

export interface CanvasAnnotatorFixtureOptions {
  readonly src?: string;
  readonly tool?: AnnotatorTool;
  readonly color?: string;
  readonly preloaded?: boolean;
  readonly width?: number;
  readonly height?: number;
}

/** Synthesizes a deterministic sample screenshot PNG data URL (with a #ff0000 marker block for redact testing). */
export function makeSampleScreenshotDataUrl(doc: Document, width = 360, height = 220): string {
  const cv = doc.createElement('canvas');
  cv.width = width;
  cv.height = height;
  const ctx = cv.getContext('2d');
  if (!ctx) return '';
  const colors = getResolvedTheme().colors;
  ctx.fillStyle = colors['--imp-surface-1'];
  ctx.fillRect(0, 0, width, height);
  ctx.fillStyle = colors['--imp-surface-3'];
  ctx.fillRect(16, 16, width - 32, 32);
  ctx.fillRect(16, 64, Math.round(width * 0.42), height - 80);
  ctx.fillStyle = '#ff0000';
  ctx.fillRect(Math.round(width * 0.52), 72, Math.round(width * 0.34), 64);
  return cv.toDataURL('image/png');
}

export const SAMPLE_SHAPES: readonly AnnotatorShape[] = Object.freeze([
  { kind: 'box', x: 14, y: 14, w: 160, h: 36 },
  { kind: 'arrow', x1: 120, y1: 160, x2: 182, y2: 112 },
  { kind: 'pen', points: [[28, 176], [56, 166], [88, 178], [116, 170]] },
  { kind: 'text', x: 24, y: 74, text: 'Check alignment' },
  { kind: 'redact', x: 184, y: 70, w: 130, h: 68 },
]);

export const canvasAnnotatorFixture = {
  tag: IMP_CANVAS_ANNOTATOR_TAG,
  title: 'Canvas Annotator',
  cohort: 'F' as const,
  tools: ANNOTATOR_TOOLS,
  states: ['empty', 'ready', 'error'] as const,
  render(
    host: HTMLElement,
    options: CanvasAnnotatorFixtureOptions = {},
  ): { readonly element: ImpCanvasAnnotator; dispose(): void } {
    const doc = host.ownerDocument;
    const el = doc.createElement(IMP_CANVAS_ANNOTATOR_TAG) as ImpCanvasAnnotator;
    el.tool = options.tool ?? 'box';
    if (options.color !== undefined) el.color = options.color;
    el.src = options.src !== undefined ? options.src : makeSampleScreenshotDataUrl(doc, options.width, options.height);
    if (options.preloaded) {
      el.addEventListener('imp-load', () => { for (const s of SAMPLE_SHAPES) el.addShape(s); }, { once: true });
    }
    host.append(el);
    return {
      element: el,
      dispose(): void {
        el.remove();
      },
    };
  },
};

export default canvasAnnotatorFixture;
