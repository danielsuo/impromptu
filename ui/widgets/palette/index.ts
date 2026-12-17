/**
 * `@imp` Palette & Shortcuts Feature Slice (`ui/widgets/palette/`) — pure ES2022 module.
 * Owns Command Palette core/providers/LLM fallback (`omni`), floating `omni` widget,
 * global keyboard shortcuts (`IMP_SHORTCUTS`), and `omni-btn` launcher.
 */
import { registerBuiltinProviders } from './builtin_commands';
import { mountDevRebuildController } from './dev_rebuild';
import { registerDefaultLlmFallback } from './llm_fallback';
import { registerOmniWidget } from './palette';
import { createCommandRegistry } from './registry';
import { createShortcutsController } from './shortcuts';
import { ensurePaletteStyles } from './styles';
import type { PaletteFeatureHandle, PaletteHostAdapter } from './types';

export { registerBuiltinProviders } from './builtin_commands';
export { registerDefaultLlmFallback } from './llm_fallback';
export { registerOmniWidget } from './palette';
export { createCommandRegistry } from './registry';
export {
  createSourcesController,
  createSourcesPopover,
  OMNIBOX_SOURCES_CHANGED_EVENT,
  OMNIBOX_SOURCES_STORAGE_KEY,
} from './sources';
export {
  createShortcutsController,
  formatChord,
  parseChord,
} from './shortcuts';
export { ensurePaletteStyles } from './styles';
export type {
  OmniGroup,
  PaletteFeatureHandle,
  PaletteHostAdapter,
  ParsedChord,
} from './types';

/** Initializes and wires the Command Palette, providers, LLM fallback, and shortcuts. */
export function registerPaletteFeature(
  host: PaletteHostAdapter,
): PaletteFeatureHandle {
  ensurePaletteStyles();
  let shortcutsRef: ImpShortcutsApi | null = null;
  const core = createCommandRegistry(host, () => shortcutsRef);
  registerBuiltinProviders(host, core);
  registerDefaultLlmFallback(host, core);
  shortcutsRef = createShortcutsController(host);
  registerOmniWidget(host, core, () => shortcutsRef);
  if (typeof window !== 'undefined' && typeof document !== 'undefined') {
    mountDevRebuildController(host);
  }

  host.onCoreReady?.(core, core.api);
  host.onShortcutsReady?.(shortcutsRef);

  return {
    core,
    commands: core.api,
    shortcuts: shortcutsRef,
  };
}
