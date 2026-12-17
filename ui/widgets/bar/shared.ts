import { createIcon, createIconSvg } from '@imp/components';
import type { BarHostAdapter } from './types';

/** Shared DOM and widget registration helpers for `ui/widgets/bar/*`. */
export interface BarDomHelpers {
  mkBtn: (
    label: string,
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ) => HTMLButtonElement;
  mkIconBtn: (
    label: string,
    iconKind: 'split' | 'chat' | 'external',
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ) => HTMLButtonElement;
  svgEl: (pathAttrs: Array<Record<string, string>>, viewBox?: string) => SVGSVGElement;
  registerBarWidget: (
    kind: string,
    title: string,
    opts: { splitMenu?: boolean; preserveDom?: boolean; ariaLabel?: string },
    render: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => void,
  ) => void;
}

/** Builds shared DOM and widget registration helpers bound to a `BarHostAdapter`. */
export function createBarHelpers(host: BarHostAdapter): BarDomHelpers {
  function mkBtn(
    label: string,
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ): HTMLButtonElement {
    const clean: Record<string, string> = { type: 'button' };
    for (const [k, v] of Object.entries(attrs)) {
      if (v != null) clean[k] = v;
    }
    const btn = host.el('button', clean, label);
    btn.onclick = onClick;
    return btn;
  }

  function mkIconBtn(
    label: string,
    iconKind: 'split' | 'chat' | 'external',
    attrs: Record<string, string | null | undefined>,
    onClick: (e: MouseEvent) => void,
  ): HTMLButtonElement {
    const btn = mkBtn('', attrs, onClick);
    btn.style.display = 'inline-flex';
    btn.style.alignItems = 'center';
    btn.style.gap = '5px';
    btn.style.whiteSpace = 'nowrap';
    const svg =
      iconKind === 'chat'
        ? createIcon('chat', 14)
        : iconKind === 'split'
          ? createIcon('split-h', 14)
          : createIconSvg(['M7 17 17 7', 'M7 7h10v10'], { size: 13, strokeWidth: 1.75 });
    if (iconKind === 'chat') {
      btn.append(svg, document.createTextNode(label));
    } else {
      btn.append(document.createTextNode(label), svg);
    }
    return btn;
  }

  function svgEl(
    pathAttrs: Array<Record<string, string>>,
    viewBox = '0 0 24 24',
  ): SVGSVGElement {
    const onlyPaths =
      viewBox === '0 0 24 24' &&
      pathAttrs.every((a) => (!a.tag || a.tag === 'path') && typeof a.d === 'string');
    if (onlyPaths) {
      return createIconSvg(
        pathAttrs.map((a) => a.d),
        { size: 16, strokeWidth: 1.75 },
      );
    }
    const svg = createIconSvg([], { size: 16, strokeWidth: 1.75 });
    svg.setAttribute('viewBox', viewBox);
    for (const attrs of pathAttrs) {
      const node = document.createElementNS('http://www.w3.org/2000/svg', attrs.tag || 'path');
      for (const [k, v] of Object.entries(attrs)) {
        if (k !== 'tag') node.setAttribute(k, v);
      }
      svg.appendChild(node);
    }
    return svg;
  }

  function registerBarWidget(
    kind: string,
    title: string,
    opts: { splitMenu?: boolean; preserveDom?: boolean; ariaLabel?: string },
    render: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => void,
  ): void {
    host.registerWidget({ kind, title, ...opts, render });
  }

  return { mkBtn, mkIconBtn, svgEl, registerBarWidget };
}
