// Dev-only Lookbook fixture for <imp-frame> (ui/SPEC.md §§2.5, 7.2.6, 7.3 #100).
// Never packed into production ui/dist/asset_manifest.json.

import { DEFAULT_FRAME_CAPABILITIES, type FrameHostBridge, type FrameProtocol, IMP_FRAME_TAG, type ImpFrame } from '../../components/frame';
import '../../components/frame';

export interface FrameFixtureOptions {
  readonly protocol?: FrameProtocol;
  readonly variant?: 'imp' | 'mcp-apps' | 'empty' | 'fault' | 'fill';
  readonly maxHeight?: number | 'fill';
  readonly hostBridge?: FrameHostBridge;
}

const IMP_SAMPLE_HTML = '<main><p>Isolated preview card rendered inside an opaque sandbox.</p><button type="button">Inspect item</button></main>';
const IMP_SAMPLE_MODULE = `
const b = window.impFrame;
await b.ready;
b.resize(136);
b.notifyReady();
`;

const MCP_SAMPLE_HTML = '<main><div style="padding:12px"><strong>MCP Apps View</strong><p>Synced with host tokens and contrast.</p></div></main>';
const MCP_SAMPLE_MODULE = `
const b = window.impFrame;
await b.ready;
await b.mcpRequest('ui/initialize', { protocolVersion: '2026-01-26', clientInfo: { name: 'sample-view', version: '1.0.0' }, capabilities: {} });
b.mcpNotify('ui/notifications/initialized', {});
b.mcpNotify('ui/notifications/size-changed', { height: 140 });
`;

export const frameFixture = {
  tag: IMP_FRAME_TAG,
  title: 'Frame',
  cohort: 'I' as const,
  states: ['empty', 'loading', 'ready', 'fault'] as const,
  protocols: ['imp', 'mcp-apps'] as const,
  render(
    host: HTMLElement,
    options: FrameFixtureOptions = {},
  ): { readonly element: ImpFrame; readonly before: HTMLButtonElement; readonly after: HTMLButtonElement; dispose(): void } {
    const doc = host.ownerDocument;
    const before = doc.createElement('button');
    before.type = 'button';
    before.textContent = 'Previous control';
    const el = doc.createElement(IMP_FRAME_TAG) as ImpFrame;
    const variant = options.variant ?? (options.protocol === 'mcp-apps' ? 'mcp-apps' : 'imp');
    el.title = variant === 'mcp-apps' ? 'MCP Apps sandbox' : 'Extension sandbox';
    el.capabilities = DEFAULT_FRAME_CAPABILITIES;
    el.maxHeight = variant === 'fill' ? 'fill' : (options.maxHeight ?? 320);
    if (variant === 'fault') {
      el.hostBridge = {
        ...options.hostBridge,
        minter: async () => { throw new Error('rate_limit'); },
      };
      el.srcHtml = IMP_SAMPLE_HTML;
    } else {
      if (options.hostBridge) el.hostBridge = options.hostBridge;
      if (variant === 'mcp-apps') {
        el.protocol = 'mcp-apps';
        el.srcHtml = MCP_SAMPLE_HTML;
        el.srcModule = MCP_SAMPLE_MODULE;
      } else if (variant !== 'empty') {
        el.protocol = 'imp';
        el.srcHtml = IMP_SAMPLE_HTML;
        el.srcModule = IMP_SAMPLE_MODULE;
      }
    }
    const after = doc.createElement('button');
    after.type = 'button';
    after.textContent = 'Next control';
    host.append(before, el, after);
    return {
      element: el,
      before,
      after,
      dispose(): void {
        el.remove();
        before.remove();
        after.remove();
      },
    };
  },
};

export default frameFixture;
