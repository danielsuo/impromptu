/** Thin ES2022 loader bridge for `ui/widgets/models/model_picker.ts`. */
(() => {
  interface ModelPickerMod {
    createModelPickerFeature: () => NonNullable<Window['IMP_MODEL_PICKER']>;
  }
  const featureUrl = '/widgets/models/model_picker.js';
  let pending: Promise<void> | null = null;

  const load = (): Promise<void> => {
    if (window.IMP_MODEL_PICKER) return Promise.resolve();
    if (!pending) {
      pending = (import(featureUrl) as Promise<ModelPickerMod>)
        .then((m) => {
          if (!window.IMP_MODEL_PICKER) {
            window.IMP_MODEL_PICKER = m.createModelPickerFeature();
            if (typeof window.TMUX_RERENDER === 'function') {
              window.TMUX_RERENDER();
            }
          }
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };

  void load().catch(() => {});
})();
