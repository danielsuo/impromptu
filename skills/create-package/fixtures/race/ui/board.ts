// Sandboxed `<imp-frame>` guest page for the illustrative `race` package.
import type {Summary} from './types.gen';

/** Block kind owned by `race`. */
export const BLOCK_KIND = 'race.board';

interface FrameTheme {
  readonly scheme?: 'light' | 'dark';
}

interface FrameBridge {
  readonly ready: Promise<unknown>;
  readonly theme: FrameTheme | null;
  readonly params?: Readonly<Record<string, unknown>> | null;
  notifyReady(): boolean;
  onTheme(fn: (theme: FrameTheme) => void): () => void;
}

/** Renders the race leaderboard card inside `container`. */
export function mount(container: HTMLElement, summary?: Summary): void {
  const root = document.createElement('section');
  root.className = 'race-board';
  root.dataset['widgetKind'] = BLOCK_KIND;

  const title = document.createElement('h2');
  title.textContent = summary
    ? `Race ${summary.scope_id} (${summary.candidates.length} candidates)`
    : 'Race Leaderboard';

  const status = document.createElement('p');
  status.className = 'race-board__meta';
  status.textContent = summary?.barrier_open
    ? `Barrier open · winner: ${summary.winner_alias ?? 'pending'}`
    : 'Barrier closed (blinded)';

  root.append(title, status);
  container.replaceChildren(root);
}

/** Connects the `<imp-frame>` bridge and mounts the board. */
export async function boot(): Promise<void> {
  const bridge = (window as Window & { readonly impFrame?: FrameBridge }).impFrame;
  if (!bridge) return;
  await bridge.ready;
  mount(document.body);
  bridge.onTheme((theme) => {
    document.documentElement.dataset['scheme'] = theme.scheme ?? 'dark';
  });
  bridge.notifyReady();
}
