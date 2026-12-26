// Zone A entry point loaded by mobile/www/index.html on capacitor://localhost.

import { mountZoneA } from './app.js';
import { ZoneAController } from './controller.js';
import { attachZoneAHostConstraints, createZoneAHostBridge } from './host_bridge.js';

export async function bootZoneA(root: HTMLElement | null = document.getElementById('imp-root')): Promise<void> {
  if (!root) return;
  const bridge = createZoneAHostBridge();
  attachZoneAHostConstraints({ bridge, root: root.ownerDocument?.documentElement ?? null });
  const controller = new ZoneAController({ bridge });
  mountZoneA({ root, controller });
  await controller.boot();
  root.dataset['zoneAReady'] = '1';
}

if (typeof document !== 'undefined') {
  void bootZoneA();
}
