import {createPopup, type ImpPopup} from './popup';

/** Configuration options for mounting a shared slide-over widget drawer host. */
export interface DrawerHostOptions {
  ariaLabel: string;
  width: string;
  className: string;
  cardClassName: string;
  dataAttr: string;
  mountInto: (container: HTMLElement, mode: 'drawer' | 'inline') => () => void;
  onClose: () => void;
}

/** Imperative lifecycle handle for an `<imp-popup variant="drawer">` host. */
export interface DrawerHost {
  ensure(): ImpPopup;
  open(): void;
  close(): void;
  getPopup(): ImpPopup | null;
}

/**
 * Create a lazy, idempotent right-side drawer host backed by `<imp-popup variant="drawer">`.
 * Shared by slide-over widget drawers (`aux`, `inbox`, `branches`, `friction`, `onboarding`).
 */
export function createDrawerHost(opts: DrawerHostOptions): DrawerHost {
  let drawerPopup: ImpPopup | null = null;

  function ensure(): ImpPopup {
    if (drawerPopup && drawerPopup.isConnected) return drawerPopup;
    const popup = createPopup({
      variant: 'drawer',
      side: 'right',
      mobileSheet: true,
      flushBody: true,
      hideHeader: true,
      ariaLabel: opts.ariaLabel,
      width: opts.width,
      className: opts.className,
      cardClassName: opts.cardClassName,
      open: false,
      onClose: opts.onClose,
    });
    popup.dataset[opts.dataAttr] = '1';
    popup.cardEl?.setAttribute('aria-label', opts.ariaLabel);
    document.body.appendChild(popup);
    drawerPopup = popup;
    if (popup.bodyEl) opts.mountInto(popup.bodyEl, 'drawer');
    return popup;
  }

  return {
    ensure,
    open() {
      ensure().open();
    },
    close() {
      if (drawerPopup?.isOpen()) {
        drawerPopup.close();
      }
    },
    getPopup() {
      return drawerPopup;
    },
  };
}
