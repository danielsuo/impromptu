import { TwoWay } from '@imp/doors';

export type WorkspaceRunCmd = (payload: TmuxCmdPayload | string) => unknown | Promise<unknown>;

export interface SelectPaneArgs {
  runCmd: WorkspaceRunCmd;
  target: string;
}

export interface SelectWindowArgs {
  runCmd: WorkspaceRunCmd;
  target: string;
}

export interface SplitWindowArgs {
  runCmd: WorkspaceRunCmd;
  target: string;
  dir: 'horizontal' | 'vertical';
  ratio: number;
  paneKind?: string;
  paneTitle?: string;
  paneSpec?: Record<string, unknown>;
}

export interface ResizePaneArgs {
  runCmd: WorkspaceRunCmd;
  target: string;
  peer?: string;
  ratio: number;
}

export interface ZoomPaneArgs {
  runCmd: WorkspaceRunCmd;
  target: string;
}

export interface ClosePaneArgs {
  runCmd: WorkspaceRunCmd;
  target: string;
}

export interface SwapPaneArgs {
  runCmd: WorkspaceRunCmd;
  a: string;
  b: string;
  selectAfter?: boolean;
}

export interface CloseFloatingArgs {
  runCmd: WorkspaceRunCmd;
  target: string;
}

/**
 * Typed `@imp/doors` Two-Way actions for workspace pane/window layout commands.
 * Always invoke through `propose(WORKSPACE_DOORS.<action>, args)`.
 */
export const WORKSPACE_DOORS = {
  selectPane: TwoWay<SelectPaneArgs, void>({
    id: 'workspace.select_pane',
    label: 'Select pane',
    capabilities: ['ui.select'],
    run: async ({ runCmd, target }) => {
      await runCmd({ cmd: 'select-pane', target });
    },
  }),

  selectWindow: TwoWay<SelectWindowArgs, void>({
    id: 'workspace.select_window',
    label: 'Select window',
    capabilities: ['ui.select'],
    run: async ({ runCmd, target }) => {
      await runCmd({ cmd: 'select-window', target });
    },
  }),

  splitWindow: TwoWay<SplitWindowArgs, void>({
    id: 'workspace.split_window',
    label: 'Split pane',
    capabilities: ['ui.layout'],
    run: async ({ runCmd, target, dir, ratio, paneKind, paneTitle, paneSpec }) => {
      const payload: TmuxCmdPayload = {
        cmd: 'split-window',
        target,
        dir,
        ratio,
      };
      if (paneKind) payload.pane_kind = paneKind;
      if (paneTitle) payload.pane_title = paneTitle;
      if (paneSpec && Object.keys(paneSpec).length > 0) payload.pane_spec = paneSpec;
      await runCmd(payload);
    },
  }),

  resizePane: TwoWay<ResizePaneArgs, void>({
    id: 'workspace.resize_pane',
    label: 'Resize pane split',
    capabilities: ['ui.layout'],
    run: async ({ runCmd, target, peer, ratio }) => {
      await runCmd({ cmd: 'resize-pane', target, ...(peer ? { peer } : {}), ratio });
    },
  }),

  zoomPane: TwoWay<ZoomPaneArgs, void>({
    id: 'workspace.zoom_pane',
    label: 'Toggle pane zoom',
    capabilities: ['ui.layout'],
    run: async ({ runCmd, target }) => {
      await runCmd({ cmd: 'resize-pane', target, zoom: true });
    },
  }),

  closePane: TwoWay<ClosePaneArgs, void>({
    id: 'workspace.close_pane',
    label: 'Close pane',
    capabilities: ['ui.layout'],
    run: async ({ runCmd, target }) => {
      await runCmd({ cmd: 'kill-pane', target });
    },
  }),

  swapPane: TwoWay<SwapPaneArgs, void>({
    id: 'workspace.swap_pane',
    label: 'Swap panes',
    capabilities: ['ui.layout'],
    run: async ({ runCmd, a, b, selectAfter }) => {
      await runCmd({ cmd: 'swap-pane', a, b });
      if (selectAfter) {
        await runCmd({ cmd: 'select-pane', target: b });
      }
    },
  }),

  closeFloating: TwoWay<CloseFloatingArgs, void>({
    id: 'workspace.close_floating',
    label: 'Close floating overlay',
    capabilities: ['ui.select'],
    run: async ({ runCmd, target }) => {
      await runCmd({ cmd: 'close-floating', target });
    },
  }),
};
