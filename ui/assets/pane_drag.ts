/** Thin ES2022 loader bridge for `ui/core/workspace/` drag controller (`@imp/*`). */
(() => {
  let activeDrag: ImpPaneDragApi | null = null;
  let queuedStage: HTMLElement | null = null;
  let queuedCtx: ImpPaneDragContext | null = null;
  let queuedDefer = false;

  const proxy: ImpPaneDragApi & { __setWorkspaceDrag?: (impl: ImpPaneDragApi) => void } = {
    bindStage(stage: HTMLElement): void {
      queuedStage = stage;
      activeDrag?.bindStage(stage);
    },
    syncContext(ctx: ImpPaneDragContext): void {
      queuedCtx = ctx;
      activeDrag?.syncContext(ctx);
    },
    isDragging(): boolean {
      return activeDrag ? activeDrag.isDragging() : false;
    },
    isActive(): boolean {
      return activeDrag ? activeDrag.isActive() : false;
    },
    cancelPending(): void {
      activeDrag?.cancelPending();
    },
    deferRender(): void {
      if (activeDrag) activeDrag.deferRender();
      else queuedDefer = true;
    },
    __setWorkspaceDrag(impl: ImpPaneDragApi): void {
      activeDrag = impl;
      if (queuedStage?.isConnected) impl.bindStage(queuedStage);
      if (queuedCtx && queuedCtx.stage.isConnected) impl.syncContext(queuedCtx);
      if (queuedDefer) {
        queuedDefer = false;
        impl.deferRender();
      }
    },
  };

  window.IMP_PANE_DRAG = proxy;
})();
