// Dev-only gallery fixture for <imp-scroll> (excluded from prod asset_manifest.json).
import { type ImpScroll, defineScroll } from '../../components/scroll';
import type { ComponentFixture } from './plot.fixture';

export const scrollFixture: ComponentFixture = {
  id: 'scroll',
  tag: 'imp-scroll',
  title: 'Scroll',
  cohort: 'V0',
  scenarios: [
    {
      id: 'pinned-stream',
      label: 'Bottom-pinned live stream with fade mask & pull-to-refresh',
      render(host) {
        defineScroll();
        const sc = document.createElement('imp-scroll') as ImpScroll;
        sc.pin = 'bottom';
        sc.fade = true;
        sc.style.blockSize = '200px';
        sc.setAttribute('aria-label', 'Live entries');
        for (let i = 1; i <= 24; i++) {
          const row = document.createElement('div');
          row.dataset['key'] = `entry-${i}`;
          row.textContent = `Entry #${i} — smooth native 60fps scrolling`;
          sc.appendChild(row);
        }
        sc.onRefresh = async () => { await Promise.resolve(); };
        let oldest = 1;
        sc.hasMore = true;
        sc.onLoadMore = async () => {
          await Promise.resolve();
          const frag = document.createDocumentFragment();
          for (let i = oldest - 6; i < oldest; i++) {
            const row = document.createElement('div');
            row.dataset['key'] = `entry-${i}`;
            row.textContent = `Entry #${i} — earlier history`;
            frag.appendChild(row);
          }
          oldest -= 6;
          sc.prepend(frag);
          sc.hasMore = oldest > -11;
        };
        host.appendChild(sc);
        return sc;
      },
    },
  ],
};

export default scrollFixture;
