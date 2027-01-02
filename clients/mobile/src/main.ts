// Zone A entry point loaded by clients/mobile/www/index.html on capacitor://localhost.

import { mountZoneA } from './app.js';
import { ZoneAController } from './controller.js';
import { attachZoneAHostConstraints, createZoneAHostBridge } from './host_bridge.js';

export async function bootZoneA(root: HTMLElement | null = document.getElementById('imp-root')): Promise<void> {
  if (!root) return;
  const initialSearch = typeof window !== 'undefined' ? (window.location?.search ?? '') : '';
  const autoOpenOnBoot = new URLSearchParams(initialSearch).get('view') !== 'switcher';
  const bridge = createZoneAHostBridge();
  attachZoneAHostConstraints({ bridge, root: root.ownerDocument?.documentElement ?? null });
  const controller = new ZoneAController({ bridge, autoOpenOnBoot });
  mountZoneA({ root, controller });
  await controller.boot();
  root.dataset['zoneAReady'] = '1';
  if (!autoOpenOnBoot && controller.state.registry.instances.length > 0) {
    void controller.refreshStatuses();
  }
  void import('./native_intake.js')
    .then((m) => m.attachZoneANativeIntake({ root, controller, bridge, initialSearch }))
    .catch(() => {});
}

if (typeof document !== 'undefined') {
  void bootZoneA();
}
