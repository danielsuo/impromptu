import type { WidgetRegistry } from '@imp/core/widgets';
import './quota.js';
import {
  _registerModelsWidgets,
  _registerWidgets,
  type ModelsPluginWidgetHost,
  type RegisterModelsWidgetsOptions,
} from './quota_model.js';

export * from './quota.js';
export * from './quota_model.js';
export * from './quota_drawer.js';
export * from './quota_pill.js';
export * from './quota_guardrails.js';

const isModelsRootHidden = (root: HTMLElement): boolean =>
  root.ownerDocument?.visibilityState === 'hidden'
  || (typeof root.closest === 'function' && Boolean(root.closest('[hidden],[data-pane-inactive="true"]')));

export function registerModelsWidgets(registry: WidgetRegistry, opts?: RegisterModelsWidgetsOptions): void {
  _registerModelsWidgets(registry, opts, isModelsRootHidden);
}

export function registerWidgets(registry: WidgetRegistry, host?: ModelsPluginWidgetHost): void {
  _registerWidgets(registry, host, isModelsRootHidden);
}
