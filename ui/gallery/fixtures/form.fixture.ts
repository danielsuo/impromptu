// Gallery Lookbook fixture for <imp-form> — JsonSchema + native composition (ui/SPEC.md §7.3 #25).
import '../../components/button';
import { type FormValidateOn, type ImpForm, type JsonSchema } from '../../components/form';
import '../../components/form';

export const SETTINGS_FIXTURE_SCHEMA: JsonSchema = {
  type: 'object',
  title: 'Workspace settings',
  required: ['handle', 'email', 'concurrency', 'channel'],
  properties: {
    handle: { type: 'string', title: 'Handle', description: 'Lowercase slug (3-24 chars).', minLength: 3, maxLength: 24, pattern: '^[a-z0-9-]+$', placeholder: 'ada-lovelace' },
    email: { type: 'string', title: 'Email', format: 'email', placeholder: 'ada@example.com' },
    concurrency: { type: 'integer', title: 'Max workers', description: 'Between 1 and 16.', minimum: 1, maximum: 16, default: 4 },
    channel: { type: 'string', title: 'Release channel', enum: ['stable', 'beta', 'nightly'], enumLabels: ['Stable', 'Beta', 'Nightly'], default: 'stable' },
    telemetry: { type: 'boolean', title: 'Enable diagnostics', default: true },
  },
};

export const formFixture = {
  tag: 'imp-form',
  title: 'Form',
  cohort: 'A' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'] as const,
  validateOn: ['blur', 'change', 'submit'] as readonly FormValidateOn[],
  render(host: HTMLElement): { readonly element: ImpForm; dispose(): void } {
    const doc = host.ownerDocument;
    const form = doc.createElement('imp-form') as ImpForm;
    form.setAttribute('aria-label', 'Workspace settings');
    form.schema = SETTINGS_FIXTURE_SCHEMA;
    form.values = { handle: 'impromptu', email: 'ada@example.com', concurrency: 4, channel: 'stable', telemetry: true };
    const footer = doc.createElement('div');
    footer.setAttribute('data-slot', 'footer');
    const rst = doc.createElement('imp-button'); rst.setAttribute('type', 'reset'); rst.setAttribute('variant', 'ghost'); rst.textContent = 'Reset';
    const sub = doc.createElement('imp-button'); sub.setAttribute('type', 'submit'); sub.setAttribute('variant', 'primary'); sub.textContent = 'Save settings';
    footer.append(rst, sub);
    form.appendChild(footer);
    host.appendChild(form);
    return { element: form, dispose(): void { host.replaceChildren(); } };
  },
};

export default formFixture;

