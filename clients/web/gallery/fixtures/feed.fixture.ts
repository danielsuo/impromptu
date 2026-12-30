// Dev-only gallery fixture for <imp-feed> (excluded from prod asset_manifest.json).
import { type FeedDefaultItem, type ImpFeed, defineFeed } from '../../components/feed';
import type { ComponentFixture } from './plot.fixture';

const BASE_TS = Date.UTC(2026, 5, 1, 16, 0, 0);

function makeMessages(count: number, start = 0): FeedDefaultItem[] {
  return Array.from({ length: count }, (_, k) => {
    const i = start + k;
    const body = i % 5 === 0
      ? `Entry **#${i}** with fenced code:\n\n\`\`\`ts\nexport const step = ${i};\n\`\`\``
      : i % 3 === 0
        ? `Entry #${i} — calm variable-height stream note spanning multiple prose lines for Fenwick height measurement.`
        : `Entry #${i} — concise check-in.`;
    return {
      id: `msg-${i}`,
      author: i % 2 === 0 ? 'Mira' : 'Assistant',
      timestamp: BASE_TS + i * 45_000,
      body,
      ...(i === count + start - 1 ? { replyCount: 2 } : {}),
    };
  });
}

export const feedFixture: ComponentFixture = {
  id: 'feed',
  tag: 'imp-feed',
  title: 'Feed',
  cohort: 'V0',
  scenarios: [
    {
      id: 'virtual-stream',
      label: 'Bottom-pinned virtualized stream with unread divider & older history',
      render(host) {
        defineFeed();
        const el = host.ownerDocument.createElement('imp-feed') as ImpFeed;
        el.style.blockSize = '320px';
        let first = 50;
        el.items = makeMessages(200, first);
        el.unreadAfterKey = 'msg-246';
        el.hasMore = first > 0;
        el.onLoadOlder = () => {
          if (first <= 0) return;
          const step = Math.min(25, first);
          first -= step;
          el.hasMore = first > 0;
          el.items = [...makeMessages(step, first), ...el.items];
        };
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'empty',
      label: 'Empty stream state',
      render(host) {
        defineFeed();
        const el = host.ownerDocument.createElement('imp-feed') as ImpFeed;
        el.style.blockSize = '180px';
        el.items = [];
        host.appendChild(el);
        return el;
      },
    },
  ],
};

export default feedFixture;
