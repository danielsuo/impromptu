/** Thin lazy ES2022 loader bridge for `ui/widgets/gallery/` (`component-gallery` pane). */
(() => {
  interface GalleryMod {
    renderComponentGalleryPane: (body: HTMLElement) => unknown;
  }

  const I = (): ImpApi | undefined => window.IMP;
  const featureUrl = '/widgets/gallery/index.js';
  let loaded: GalleryMod | null = null;
  let pending: Promise<GalleryMod> | null = null;

  const load = (): Promise<GalleryMod> => {
    if (loaded) return Promise.resolve(loaded);
    if (!pending) {
      pending = (import(featureUrl) as Promise<GalleryMod>)
        .then((mod) => {
          loaded = mod;
          return mod;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };

  const desc: WidgetDescriptor = {
    kind: 'component-gallery',
    title: 'Component Gallery',
    splitMenu: true,
    preserveDom: true,
    ariaLabel: '@imp/components Component Gallery',
    render: (body: HTMLElement) => {
      if (loaded) loaded.renderComponentGalleryPane(body);
      else void load().then((mod) => mod.renderComponentGalleryPane(body));
    },
  };

  const reg = I()?.registerWidget;
  if (typeof reg === 'function') {
    reg(desc);
  } else {
    window.TMUX_WIDGETS = window.TMUX_WIDGETS || {};
    window.TMUX_WIDGETS[desc.kind] = desc.render as unknown as TmuxWidgetFn;
    I()?.ensureSplitKind?.(desc.kind, desc.title || desc.kind);
  }
})();
